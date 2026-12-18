/**
 * Web Starlink 模式下必须在浏览器本地兜底的 Tauri 命令（对应 `starlink.rs` 的 `LOCAL_ONLY_COMMANDS`）。
 */
import { clearWebAssetCache } from "./webAssets";
import { webStarlinkClient } from "./webClient";
import {
  downloadBase64File,
  isVirtualFilePath,
  readVirtualAttachment,
  readVirtualLocalFile,
} from "./webFiles";
import type { PromptImage } from "../types";

export const WEB_LOCAL_COMMANDS = new Set([
  "starlink_status",
  "starlink_connect",
  "starlink_disconnect",
  "starlink_set_host_enabled",
  "starlink_subscribe",
  "starlink_unsubscribe",
  "starlink_emit",
  "start_window_drag",
  "show_main_window",
  "set_window_background_color",
  "minimize_window",
  "toggle_window_maximize",
  "get_window_layout",
  "set_window_layout",
  "clipboard_image",
  "clipboard_file_paths",
  "read_local_attachment",
  "open_url",
  "take_restore_thread",
  "signature_pending",
  "meteor_set_shortcut_recording",
  "starlink_read_local_file",
  "starlink_write_local_file",
]);

function blobToBase64(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = String(reader.result ?? "");
      const idx = result.indexOf(",");
      resolve(idx >= 0 ? result.slice(idx + 1) : result);
    };
    reader.onerror = () => reject(reader.error ?? new Error("读取剪贴板图片失败"));
    reader.readAsDataURL(blob);
  });
}

async function readBrowserClipboardImage(): Promise<PromptImage | null> {
  if (typeof navigator === "undefined" || typeof navigator.clipboard?.read !== "function") {
    return null;
  }
  try {
    const items = await navigator.clipboard.read();
    for (const item of items) {
      const mimeType = item.types.find((type) => type.startsWith("image/"));
      if (!mimeType) continue;
      const blob = await item.getType(mimeType);
      const data = await blobToBase64(blob);
      const ext = mimeType.split("/")[1] || "png";
      return {
        name: `clipboard.${ext}`,
        mimeType,
        data,
        size: blob.size,
      };
    }
  } catch {
    // 移动端浏览器未授权 clipboard.read 时静默返回 null，常规粘贴仍由 paste 事件处理。
  }
  return null;
}

export function isWebLocalCommand(cmd: string): boolean {
  return cmd.startsWith("plugin:") || WEB_LOCAL_COMMANDS.has(cmd);
}

export async function invokeWebLocalCommand<T = unknown>(
  cmd: string,
  args?: Record<string, unknown>,
): Promise<T> {
  switch (cmd) {
    case "starlink_status":
      return webStarlinkClient.getStatus() as T;
    case "starlink_connect":
      return (await webStarlinkClient.connect(
        String(args?.server ?? ""),
        String(args?.token ?? ""),
      )) as T;
    case "starlink_disconnect":
      clearWebAssetCache();
      return webStarlinkClient.disconnect() as T;
    case "starlink_set_host_enabled":
      // 浏览器端不能作为被控 Host，原样返回当前状态。
      return webStarlinkClient.getStatus() as T;
    case "starlink_subscribe":
      webStarlinkClient.subscribe(String(args?.event ?? ""));
      return undefined as T;
    case "starlink_unsubscribe":
      webStarlinkClient.unsubscribe(String(args?.event ?? ""));
      return undefined as T;
    case "starlink_emit":
      webStarlinkClient.emit(String(args?.event ?? ""), args?.payload ?? null);
      return undefined as T;
    case "open_url": {
      const url = String(args?.url ?? "").trim();
      if (/^https?:\/\//i.test(url) && typeof window !== "undefined") {
        window.open(url, "_blank", "noopener,noreferrer");
      }
      return undefined as T;
    }
    case "clipboard_image":
      return (await readBrowserClipboardImage()) as T;
    case "clipboard_file_paths":
      return [] as unknown as T;
    case "read_local_attachment": {
      const path = String(args?.path ?? "");
      if (isVirtualFilePath(path)) {
        return (await readVirtualAttachment(path)) as T;
      }
      throw new Error("浏览器环境不支持按本机绝对路径直接读取文件");
    }
    case "starlink_read_local_file": {
      const path = String(args?.path ?? "");
      if (isVirtualFilePath(path)) {
        return (await readVirtualLocalFile(path)) as T;
      }
      throw new Error("浏览器环境不支持按本机绝对路径直接读取文件");
    }
    case "starlink_write_local_file": {
      const path = String(args?.path ?? "");
      const dataBase64 = String(args?.dataBase64 ?? "");
      downloadBase64File(path, dataBase64);
      return undefined as T;
    }
    case "plugin:app|version":
      return (webStarlinkClient.getStatus().hostVersion || "") as T;
    case "get_window_layout":
    case "take_restore_thread":
    case "signature_pending":
      return null as T;
    case "start_window_drag":
    case "show_main_window":
    case "set_window_layout":
    case "meteor_set_shortcut_recording":
    default:
      return undefined as T;
  }
}
