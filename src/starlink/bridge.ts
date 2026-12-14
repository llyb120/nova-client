/**
 * Starlink 桥接层：A 机前端透明操作 B 机后端。
 *
 * 这个模块**必须最先加载**（在 ./App 与 ./store 之前），因为要在任何应用代码读
 * localStorage / 注册事件监听之前把本地存储隔离好。
 *
 * 三条远端链路（Commands 由 Rust 拦截，这里只管后两条）：
 *   - Events：`starlink:remote-event` → 本模块登记的远端回调。
 *   - Channels：`starlink:channel` → `__TAURI_INTERNALS__.runCallback(chId, { message, index })`。
 */
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { createSignal } from "solid-js";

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
  enabled: true,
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
export { starlinkStatus };

export function isStarlinkActive(): boolean {
  return starlinkStatus().active;
}

const reconnectHandlers = new Set<() => void>();

let starlinkReloading = false;

/**
 * 断线重连恢复后回调：重连期间漏掉的事件（事件订阅、文件列表、会话增量）需要主动补。
 * 只在「之前不是 connected、现在变成 connected」时触发，首次连接不算。
 */
export function onStarlinkReconnected(cb: () => void): () => void {
  reconnectHandlers.add(cb);
  return () => reconnectHandlers.delete(cb);
}

function mergeStatus(payload: Partial<StarlinkStatus> | null | undefined): StarlinkStatus {
  const prev = starlinkStatus();
  const next = { ...prev, ...(payload ?? {}) };
  next.host = { ...EMPTY_HOST, ...(payload?.host ?? prev.host) };
  setStarlinkStatus(next);
  if (prev.active && prev.state !== "connected" && next.active && next.state === "connected") {
    for (const handler of [...reconnectHandlers]) {
      try {
        handler();
      } catch (error) {
        console.error("[starlink] 重连回调失败", error);
      }
    }
  }
  return next;
}

export async function refreshStarlinkStatus(): Promise<StarlinkStatus> {
  try {
    return mergeStatus(await invoke<StarlinkStatus>("starlink_status"));
  } catch {
    return starlinkStatus();
  }
}

/** 连通后必须整页重载：App 与 store 已在 Starlink 未激活时初始化过。 */
export async function connectStarlink(server: string, token: string): Promise<StarlinkStatus> {
  const status = await invoke<StarlinkStatus>("starlink_connect", { server, token });
  setStarlinkStatus({ ...EMPTY_STATUS, ...status, host: { ...EMPTY_HOST, ...status.host } });
  // 即将切到目标机：pagehide 不得再向目标机（或本机旧视图）发 close/detach。
  starlinkReloading = true;
  window.location.reload();
  return status;
}

export async function disconnectStarlink(): Promise<StarlinkStatus> {
  const status = await invoke<StarlinkStatus>("starlink_disconnect");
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

/** 本机是否允许被其他 Nova 接入；命令已落盘，回值里带最新状态。 */
export async function setStarlinkHostEnabled(enabled: boolean): Promise<StarlinkStatus> {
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
  if (first) await invoke("starlink_subscribe", { event }).catch(() => {});
  // 订阅往返期间调用方可能已经注销：补一次退订。
  // 但若同一个 event 上已经有后来注册的 listener（set 非空），退订会把它们一并干掉。
  if (!remoteListeners.has(event) || remoteListeners.get(event)!.size === 0) {
    remoteListeners.delete(event);
    if (first) void invoke("starlink_unsubscribe", { event }).catch(() => {});
  }
  return dispose;
}

export function unregisterRemoteListener(event: string, handler: RemoteListener): void {
  const set = remoteListeners.get(event);
  if (!set) return;
  set.delete(handler);
  if (set.size === 0) {
    remoteListeners.delete(event);
    void invoke("starlink_unsubscribe", { event }).catch(() => {});
  }
}

export function emitRemoteEvent(event: string, payload?: unknown): Promise<void> {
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

/**
 * A/B 两机的 fd:lastUsed、fd:theme 等键会互相污染。Starlink 激活时按目标机加前缀，
 * 等于给每台目标机一份独立的本地存储；只包 localStorage，localStorage 的方法被别的
 * 对象调用时不改动（避免影响 sessionStorage 之类）。
 */
function isolateLocalStorage(targetId: string): void {
  const prefix = `__sl:${targetId}:`;
  const proto = Storage.prototype as unknown as Record<string, (key: string, ...rest: unknown[]) => unknown>;
  const wrap = (name: "getItem" | "setItem" | "removeItem") => {
    const original = proto[name];
    if (typeof original !== "function") return;
    proto[name] = function (this: Storage, key: string, ...rest: unknown[]) {
      return this === window.localStorage ? original.call(this, prefix + key, ...rest) : original.call(this, key, ...rest);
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

/**
 * 在 `src/index.tsx` 主窗口分支最顶部 await 一次。
 * 返回 true 表示当前处于 Starlink 激活态（此后 App 调用的一切都会转发到目标机）。
 */
export async function initStarlinkBridge(): Promise<boolean> {
  if (initialized) return isStarlinkActive();
  initialized = true;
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
  return status.active;
}
