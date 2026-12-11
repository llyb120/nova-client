/**
 * `@tauri-apps/api/webview` 的 Starlink 兼容层：
 * 桌面 Tauri 下原样透传；纯浏览器 Web Starlink 模式下返回空拖放监听，防止崩溃。
 */
import * as realWebview from "@tauri-apps/api/webview";
import { isTauriRuntime } from "./env";

export * from "@tauri-apps/api/webview";

const webWebviewStub = {
  label: "main",
  onDragDropEvent: async () => () => {},
};

export function getCurrentWebview(): ReturnType<typeof realWebview.getCurrentWebview> {
  if (isTauriRuntime()) return realWebview.getCurrentWebview();
  return webWebviewStub as unknown as ReturnType<typeof realWebview.getCurrentWebview>;
}
