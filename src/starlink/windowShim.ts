/**
 * `@tauri-apps/api/window` 的 Starlink 兼容层：
 * 桌面 Tauri 下原样透传；纯浏览器 Web Starlink 模式下提供安全空实现。
 */
import * as realWindow from "@tauri-apps/api/window";
import { isTauriRuntime } from "./env";

export * from "@tauri-apps/api/window";

const webWindowStub = {
  label: "main",
  isMaximized: async () => false,
  onResized: async () => () => {},
  onFocusChanged: async () => () => {},
  onCloseRequested: async () => () => {},
  minimize: async () => {},
  maximize: async () => {},
  unmaximize: async () => {},
  toggleMaximize: async () => {},
  startDragging: async () => {},
  close: async () => {},
  show: async () => {},
  hide: async () => {},
  setFocus: async () => {},
  setTitle: async (title: string) => {
    if (typeof document !== "undefined" && title) document.title = title;
  },
};

export function getCurrentWindow(): ReturnType<typeof realWindow.getCurrentWindow> {
  if (isTauriRuntime()) return realWindow.getCurrentWindow();
  return webWindowStub as unknown as ReturnType<typeof realWindow.getCurrentWindow>;
}
