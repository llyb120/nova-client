/**
 * `@tauri-apps/api/event` 的 Starlink 版本。
 *
 * 桌面 Tauri：
 *   - 留在 A 本机的事件：`tauri://*`、`starlink:*`、`session-shortcut:*`。
 *   - 其余事件在 Starlink 激活时向目标机订阅，payload 语义不变。
 * 纯浏览器 Web Starlink：
 *   - `tauri://*` / `session-shortcut:*` 为空实现，`starlink:*` 走本机内存事件总线；
 *   - 其余全部走远端 Starlink WebSocket 订阅与推送。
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
import {
  emitLocalWebEvent,
  emitRemoteEvent,
  isStarlinkActive,
  registerLocalWebEvent,
  registerRemoteListener,
} from "./bridge";
import { isTauriRuntime } from "./env";

export type { Event, EventCallback, EventName, EventTarget, Options, UnlistenFn } from "@tauri-apps/api/event";
export { TauriEvent };

function staysLocal(event: string): boolean {
  // 由目标机桌面消费的指令不能在每个远端视图再次执行。
  return /^(remote-terminal:|prompt-queue:|remote-prompt:|fire:start$)/.test(event) || event.startsWith("tauri://") || event.startsWith("starlink:") || event.startsWith("session-shortcut:");
}

function remoteEventHook(event: string, handler: EventCallback<unknown>): Promise<() => void> {
  // 直接返回 registerRemoteListener 的 Promise：subscribe 帧发出后才算注册完成。
  return registerRemoteListener(event, (payload, entry) => {
    handler({ event: entry.event, id: entry.id, payload } as Event<unknown>);
  });
}

function localWebHook(event: string, handler: EventCallback<unknown>): Promise<() => void> {
  if (event.startsWith("starlink:")) {
    const off = registerLocalWebEvent(event, (payload) => {
      handler({ event, id: 0, payload } as Event<unknown>);
    });
    return Promise.resolve(off);
  }
  return Promise.resolve(() => {});
}

export function listen<T>(event: string, handler: EventCallback<T>, options?: Options): Promise<() => void> {
  if (!isTauriRuntime()) {
    if (staysLocal(event)) return localWebHook(event, handler as EventCallback<unknown>);
    return remoteEventHook(event, handler as EventCallback<unknown>);
  }
  if (!isStarlinkActive() || staysLocal(event)) return localListen(event, handler, options);
  return remoteEventHook(event, handler as EventCallback<unknown>);
}

export async function once<T>(event: string, handler: EventCallback<T>, options?: Options): Promise<() => void> {
  if (!isTauriRuntime()) {
    let fired = false;
    let off: (() => void) | undefined;
    const hook = staysLocal(event) ? localWebHook : remoteEventHook;
    off = await hook(event, (payload) => {
      if (fired) return;
      fired = true;
      handler(payload as Event<T>);
      off?.();
    });
    if (fired) off();
    return off;
  }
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
  if (!isTauriRuntime()) {
    if (staysLocal(event)) {
      if (event.startsWith("starlink:")) emitLocalWebEvent(event, payload);
      return;
    }
    return emitRemoteEvent(event, payload);
  }
  if (!isStarlinkActive() || staysLocal(event)) return localEmit(event, payload);
  return emitRemoteEvent(event, payload);
}

/** 目标机侧只有一个 webview，`emitTo` 的定位语义在远端不存在，等同 `emit`。 */
export async function emitTo<T>(target: EventTarget | string, event: string, payload?: T): Promise<void> {
  if (!isTauriRuntime()) {
    if (staysLocal(event)) {
      if (event.startsWith("starlink:")) emitLocalWebEvent(event, payload);
      return;
    }
    return emitRemoteEvent(event, payload);
  }
  if (!isStarlinkActive() || staysLocal(event)) return localEmitTo(target, event, payload);
  return emitRemoteEvent(event, payload);
}
