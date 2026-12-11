/**
 * 浏览器端虚拟文件选择、下载与模态对话框桥接（供 Web Starlink 模式下 dialogShim 与本地命令复用）。
 */
import { createSignal } from "solid-js";
import type { PromptImage } from "../types";

export interface WebDialogFilter {
  name?: string;
  extensions: string[];
}

export interface WebDialogRequest {
  kind: "message" | "confirm";
  title: string;
  body: string;
  okLabel: string;
  cancelLabel: string;
  tone?: "info" | "warning" | "error";
}

const VIRTUAL_FILE_PREFIX = "web-file://";
const VIRTUAL_SAVE_PREFIX = "web-save://";

const virtualFiles = new Map<string, File>();
let virtualFileSeq = 0;

function acceptFromFilters(filters?: WebDialogFilter[]): string {
  if (!filters || filters.length === 0) return "";
  const exts: string[] = [];
  for (const filter of filters) {
    for (const ext of filter.extensions ?? []) {
      const clean = ext.trim().replace(/^\.+/, "");
      if (!clean || clean === "*") return "";
      exts.push(`.${clean}`);
    }
  }
  return exts.join(",");
}

function guessMimeType(name: string): string {
  const ext = name.split(".").pop()?.toLowerCase() ?? "";
  switch (ext) {
    case "png": return "image/png";
    case "jpg":
    case "jpeg": return "image/jpeg";
    case "gif": return "image/gif";
    case "webp": return "image/webp";
    case "bmp": return "image/bmp";
    case "svg": return "image/svg+xml";
    case "pdf": return "application/pdf";
    case "json": return "application/json";
    case "zip": return "application/zip";
    case "md":
    case "markdown": return "text/markdown";
    case "txt": return "text/plain";
    default: return "application/octet-stream";
  }
}

export function isVirtualFilePath(path: string): boolean {
  return path.startsWith(VIRTUAL_FILE_PREFIX);
}

export function isVirtualSavePath(path: string): boolean {
  return path.startsWith(VIRTUAL_SAVE_PREFIX);
}

export function registerVirtualFile(file: File): string {
  const id = ++virtualFileSeq;
  const safeName = file.name || `file-${id}`;
  const path = `${VIRTUAL_FILE_PREFIX}${id}/${safeName}`;
  virtualFiles.set(path, file);
  // 控制缓存上限，防止长时间打开页面堆积。
  if (virtualFiles.size > 64) {
    const oldest = virtualFiles.keys().next().value;
    if (oldest) virtualFiles.delete(oldest);
  }
  return path;
}

export function pickBrowserFiles(options: {
  multiple?: boolean;
  filters?: WebDialogFilter[];
} = {}): Promise<string | string[] | null> {
  if (typeof document === "undefined") return Promise.resolve(null);
  return new Promise((resolve) => {
    const input = document.createElement("input");
    input.type = "file";
    input.multiple = options.multiple === true;
    const accept = acceptFromFilters(options.filters);
    if (accept) input.accept = accept;
    input.style.position = "fixed";
    input.style.left = "-9999px";
    input.style.opacity = "0";
    document.body.appendChild(input);

    let settled = false;
    const finish = (value: string | string[] | null) => {
      if (settled) return;
      settled = true;
      window.removeEventListener("focus", onWindowFocus);
      input.remove();
      resolve(value);
    };
    const onWindowFocus = () => {
      // 某些移动端浏览器取消文件选择不触发 cancel 事件；回焦后延迟兜底。
      window.setTimeout(() => {
        if (!settled && (!input.files || input.files.length === 0)) {
          finish(null);
        }
      }, 450);
    };

    input.addEventListener("change", () => {
      const files = Array.from(input.files ?? []);
      if (files.length === 0) {
        finish(null);
        return;
      }
      const paths = files.map(registerVirtualFile);
      finish(options.multiple ? paths : paths[0]);
    });
    input.addEventListener("cancel", () => finish(null));
    window.addEventListener("focus", onWindowFocus, { once: true });
    input.click();
  });
}

function fileToBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = String(reader.result ?? "");
      const idx = result.indexOf(",");
      resolve(idx >= 0 ? result.slice(idx + 1) : result);
    };
    reader.onerror = () => reject(reader.error ?? new Error("读取所选文件失败"));
    reader.readAsDataURL(file);
  });
}

export async function readVirtualAttachment(path: string): Promise<PromptImage> {
  const file = virtualFiles.get(path);
  if (!file) throw new Error("浏览器本地文件句柄已过期，请重新选择文件");
  const data = await fileToBase64(file);
  return {
    name: file.name || "附件",
    mimeType: file.type || guessMimeType(file.name),
    data,
    size: file.size,
  };
}

export async function readVirtualLocalFile(path: string): Promise<{ name: string; dataBase64: string }> {
  const file = virtualFiles.get(path);
  if (!file) throw new Error("浏览器本地文件句柄已过期，请重新选择文件");
  const dataBase64 = await fileToBase64(file);
  return { name: file.name || "file", dataBase64 };
}

export function createVirtualSavePath(defaultPath?: string): string {
  const clean = (defaultPath ?? "nova-export.bin").trim().split(/[\\/]/).pop() || "nova-export.bin";
  return `${VIRTUAL_SAVE_PREFIX}${clean}`;
}

export function downloadBase64File(path: string, dataBase64: string): void {
  const filename = path.startsWith(VIRTUAL_SAVE_PREFIX)
    ? path.slice(VIRTUAL_SAVE_PREFIX.length) || "nova-export.bin"
    : path.split(/[\\/]/).pop() || "nova-export.bin";
  const binary = atob(dataBase64.trim());
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  const blob = new Blob([bytes], { type: guessMimeType(filename) });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  link.style.display = "none";
  document.body.appendChild(link);
  link.click();
  window.setTimeout(() => {
    link.remove();
    URL.revokeObjectURL(url);
  }, 1500);
}

// ---------------------------------------------------------------- Web 模态框队列

const [pendingWebDialog, setPendingWebDialog] = createSignal<WebDialogRequest | null>(null);
export { pendingWebDialog };

interface QueuedDialog {
  request: WebDialogRequest;
  resolve: (value: boolean) => void;
}

const dialogQueue: QueuedDialog[] = [];
let activeDialog: QueuedDialog | null = null;
let dialogHostMounted = false;

export function setWebDialogHostMounted(mounted: boolean): void {
  dialogHostMounted = mounted;
}

function pumpDialogQueue(): void {
  if (activeDialog || dialogQueue.length === 0) return;
  activeDialog = dialogQueue.shift() ?? null;
  setPendingWebDialog(activeDialog?.request ?? null);
}

export function resolveWebDialog(result: boolean): void {
  const current = activeDialog;
  activeDialog = null;
  setPendingWebDialog(null);
  current?.resolve(result);
  pumpDialogQueue();
}

export function openWebDialog(request: WebDialogRequest): Promise<boolean> {
  if (!dialogHostMounted && typeof window !== "undefined") {
    if (request.kind === "confirm") {
      return Promise.resolve(window.confirm(request.title ? `${request.title}\n\n${request.body}` : request.body));
    }
    window.alert(request.title ? `${request.title}\n\n${request.body}` : request.body);
    return Promise.resolve(true);
  }
  return new Promise<boolean>((resolve) => {
    dialogQueue.push({ request, resolve });
    pumpDialogQueue();
  });
}
