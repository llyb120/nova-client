/**
 * `@tauri-apps/api/core` 的 Starlink 版本：除 `convertFileSrc` 外全部原样透传。
 *
 * 图片路径来自目标机，不能交给 A 的本机 asset 协议（那个只认 A 的文件系统与白名单）。
 * Starlink 激活时改指向 Rust 注册的 `starlink-asset`，由它向目标机取字节再回给浏览器。
 */
import { convertFileSrc as localConvertFileSrc } from "@tauri-apps/api/core";
import { isStarlinkActive } from "./bridge";

export {
  Channel,
  PluginListener,
  Resource,
  SERIALIZE_TO_IPC_FN,
  addPluginListener,
  checkPermissions,
  invoke,
  isTauri,
  requestPermissions,
  transformCallback,
} from "@tauri-apps/api/core";
export type { InvokeArgs, InvokeOptions, PermissionState } from "@tauri-apps/api/core";

export function convertFileSrc(filePath: string, protocol = "asset"): string {
  const next = isStarlinkActive() && protocol === "asset" ? "starlink-asset" : protocol;
  return localConvertFileSrc(filePath, next);
}
