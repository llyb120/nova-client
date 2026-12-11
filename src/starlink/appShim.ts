/**
 * `@tauri-apps/api/app` 的 Starlink 版本：除 `getVersion` 外全部原样透传。
 *
 * Starlink 下展示的「当前版本」应是目标机的版本（设置页、关于页会读它）。
 */
import { getVersion as localGetVersion } from "@tauri-apps/api/app";
import { isStarlinkActive, starlinkStatus } from "./bridge";

export {
  BundleType,
  defaultWindowIcon,
  exit,
  fetchDataStoreIdentifiers,
  getName,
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

export function getVersion(): Promise<string> {
  if (isStarlinkActive()) {
    const version = starlinkStatus().hostVersion;
    if (version) return Promise.resolve(version);
  }
  return localGetVersion();
}
