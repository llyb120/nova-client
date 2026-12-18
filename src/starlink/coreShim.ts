/**
 * `@tauri-apps/api/core` 的 Starlink 版本：
 * - 桌面 Tauri：除 Starlink 激活时 `convertFileSrc` 改走 `starlink-asset` 外，其余全部透传真实 Tauri API。
 * - 纯浏览器 Web Starlink：`invoke`、`Channel`、`convertFileSrc`、`isTauri` 全部切到浏览器 WebSocket 传输层。
 */
import {
  Channel as LocalChannel,
  convertFileSrc as localConvertFileSrc,
  invoke as localInvoke,
  isTauri as localIsTauri,
  SERIALIZE_TO_IPC_FN,
  transformCallback as localTransformCallback,
  type InvokeArgs,
  type InvokeOptions,
} from "@tauri-apps/api/core";
import { isStarlinkActive } from "./bridge";
import { isTauriRuntime } from "./env";
import { webConvertFileSrc } from "./webAssets";
import { registerWebChannelCallback, WebChannel, webStarlinkClient } from "./webClient";
import { invokeWebLocalCommand, isWebLocalCommand } from "./webLocalCommands";

export {
  PluginListener,
  Resource,
  SERIALIZE_TO_IPC_FN,
  addPluginListener,
  checkPermissions,
  requestPermissions,
} from "@tauri-apps/api/core";
export type { InvokeArgs, InvokeOptions, PermissionState } from "@tauri-apps/api/core";

export function isTauri(): boolean {
  return isTauriRuntime() && localIsTauri();
}

export function transformCallback<T = unknown>(callback?: (response: T) => void, once = false): number {
  if (isTauriRuntime()) return localTransformCallback(callback, once);
  return registerWebChannelCallback((raw) => {
    callback?.(raw.message as T);
  });
}

export class Channel<T = unknown> {
  id!: number;
  dispose?: () => void;
  onmessage!: (response: T) => void;
  [SERIALIZE_TO_IPC_FN]!: () => string;
  toJSON!: () => string;

  constructor(onmessage?: (response: T) => void) {
    if (isTauriRuntime()) {
      return new LocalChannel<T>(onmessage) as unknown as Channel<T>;
    }
    return new WebChannel<T>(onmessage) as unknown as Channel<T>;
  }
}

export function invoke<T>(cmd: string, args?: InvokeArgs, options?: InvokeOptions): Promise<T> {
  if (isTauriRuntime()) {
    return localInvoke<T>(cmd, args, options);
  }
  if (isWebLocalCommand(cmd)) {
    return invokeWebLocalCommand<T>(cmd, (args && typeof args === "object" && !Array.isArray(args) && !(args instanceof Uint8Array) && !(args instanceof ArrayBuffer))
      ? (args as Record<string, unknown>)
      : undefined);
  }
  const headers: Record<string, string> | undefined = options?.headers
    ? (options.headers instanceof Headers
      ? Object.fromEntries(options.headers.entries())
      : Array.isArray(options.headers)
        ? Object.fromEntries(options.headers)
        : options.headers)
    : undefined;
  return webStarlinkClient.invoke<T>(
    cmd,
    args as Record<string, unknown> | Uint8Array | ArrayBuffer | number[] | undefined,
    headers,
  );
}

export function convertFileSrc(filePath: string, protocol = "asset"): string {
  if (!isTauriRuntime()) {
    return webConvertFileSrc(filePath);
  }
  const next = isStarlinkActive() && protocol === "asset" ? "starlink-asset" : protocol;
  return localConvertFileSrc(filePath, next);
}
