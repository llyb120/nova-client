/**
 * `@tauri-apps/api/event` 的 Starlink 版本。
 *
 * Tauri 2 的 `window.__TAURI_INTERNALS__.invoke` 是 writable:false、configurable:false，
 * 改不动；所以用 Vite 把业务代码的 import 指到这里，由本模块决定走本机还是目标机。
 *
 * 留在 A 本机的事件：`tauri://*`（窗口生命周期，由 A 的窗口本体发出）、`starlink:*`
 * （Starlink 自身状态）、`session-shortcut:*`（A 的全局快捷键）。
 * 其余事件在 Starlink 激活时向目标机订阅，payload 语义不变。
 */
import {
  emit as localEmit,
  emitTo as localEmitTo,
  listen as localListen,
  once as localOnce,
  TauriEvent,
  type Event,
  type EventCallback,
  type EventTarget,
  type Options,
} from "@tauri-apps/api/event";
import { emitRemoteEvent, isStarlinkActive, registerRemoteListener } from "./bridge";

export type { Event, EventCallback, EventName, EventTarget, Options, UnlistenFn } from "@tauri-apps/api/event";
export { TauriEvent };

function staysLocal(event: string): boolean {
  return event.startsWith("tauri://") || event.startsWith("starlink:") || event.startsWith("session-shortcut:");
}

function remoteEventHook(event: string, handler: EventCallback<unknown>): Promise<() => void> {
  // 直接返回 registerRemoteListener 的 Promise：subscribe 帧发出后才算注册完成。
  return registerRemoteListener(event, (payload, entry) => {
    handler({ event: entry.event, id: entry.id, payload } as Event<unknown>);
  });
}

export function listen<T>(event: string, handler: EventCallback<T>, options?: Options): Promise<() => void> {
  if (!isStarlinkActive() || staysLocal(event)) return localListen(event, handler, options);
  return remoteEventHook(event, handler as EventCallback<unknown>);
}

export async function once<T>(event: string, handler: EventCallback<T>, options?: Options): Promise<() => void> {
  if (!isStarlinkActive() || staysLocal(event)) return localOnce(event, handler, options);
  let fired = false;
  // 事件可能在 subscribe 往返期间就到达，那时 off 还没赋值：用可选调用避开 TDZ。
  let off: (() => void) | undefined;
  off = await remoteEventHook(event, (payload) => {
    if (fired) return;
    fired = true;
    handler(payload as Event<T>);
    off?.();
  });
  if (fired) off();
  return off;
}

export async function emit<T>(event: string, payload?: T): Promise<void> {
  if (!isStarlinkActive() || staysLocal(event)) return localEmit(event, payload);
  return emitRemoteEvent(event, payload);
}

/** 目标机侧只有一个 webview，`emitTo` 的定位语义在远端不存在，等同 `emit`。 */
export async function emitTo<T>(target: EventTarget | string, event: string, payload?: T): Promise<void> {
  if (!isStarlinkActive() || staysLocal(event)) return localEmitTo(target, event, payload);
  return emitRemoteEvent(event, payload);
}
