/**
 * `@tauri-apps/api/app` 的 Starlink 版本：
 * Starlink 下展示的「当前版本」应是目标机的版本；纯浏览器模式下安全兜底不调 Tauri 原生接口。
 */
import { getName as localGetName, getVersion as localGetVersion } from "@tauri-apps/api/app";
import { isStarlinkActive, starlinkStatus } from "./bridge";
import { isTauriRuntime } from "./env";

export {
  BundleType,
  defaultWindowIcon,
  exit,
  fetchDataStoreIdentifiers,
  getBundleType,
  getIdentifier,
  getTauriVersion,
  hide,
  onBackButtonPress,
  removeDataStore,
  setDockVisibility,
  setTheme,
  show,
  supportsMultipleWindows,
} from "@tauri-apps/api/app";
export type { OnBackButtonPressPayload } from "@tauri-apps/api/app";

declare const __NOVA_APP_VERSION__: string | undefined;

export function getName(): Promise<string> {
  if (!isTauriRuntime()) return Promise.resolve("Nova");
  return localGetName();
}

export function getVersion(): Promise<string> {
  if (isStarlinkActive() || !isTauriRuntime()) {
    const version = starlinkStatus().hostVersion;
    if (version) return Promise.resolve(version);
    if (!isTauriRuntime()) {
      return Promise.resolve(typeof __NOVA_APP_VERSION__ === "string" ? __NOVA_APP_VERSION__ : "web");
    }
  }
  return localGetVersion();
}
