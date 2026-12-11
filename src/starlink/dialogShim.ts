/**
 * `@tauri-apps/plugin-dialog` 的 Starlink 版本。
 *
 * - 桌面 Starlink：「选目录」落到目标机的 RemoteDirPickerModal；选文件/保存/弹窗走本机原生对话框。
 * - 纯浏览器 Web Starlink：
 *   - 选目录：同样落到目标机 RemoteDirPickerModal；
 *   - 选文件：触发浏览器 `<input type="file">`（手机可直选相册/文件），返回虚拟句柄供附件与导入读取；
 *   - 保存文件：返回虚拟保存路径，后续写入自动触发浏览器文件下载；
 *   - confirm / ask / message：走内置风格统一弹窗（WebDialogHost）。
 */
import {
  ask as localAsk,
  confirm as localConfirm,
  message as localMessage,
  open as localOpen,
  save as localSave,
  type ConfirmDialogOptions,
  type DialogFilter,
  type MessageDialogOptions,
  type OpenDialogOptions,
  type OpenDialogReturn,
  type SaveDialogOptions,
} from "@tauri-apps/plugin-dialog";
import { isStarlinkActive, openRemoteDirectoryPicker } from "./bridge";
import { isTauriRuntime } from "./env";
import { createVirtualSavePath, openWebDialog, pickBrowserFiles } from "./webFiles";

export type { ConfirmDialogOptions, DialogFilter, MessageDialogOptions, OpenDialogOptions, OpenDialogReturn, SaveDialogOptions };

function parseDialogOptions(options?: string | ConfirmDialogOptions | MessageDialogOptions) {
  if (typeof options === "string") {
    return { title: options, kind: "info" as const, okLabel: "确定", cancelLabel: "取消" };
  }
  const obj = options ?? {};
  return {
    title: obj.title ?? "",
    kind: obj.kind ?? ("info" as const),
    okLabel: obj.okLabel ?? "确定",
    cancelLabel: "cancelLabel" in obj && typeof obj.cancelLabel === "string" ? obj.cancelLabel : "取消",
  };
}

export function openDialog<T extends OpenDialogOptions>(options?: T): Promise<OpenDialogReturn<T>> {
  if ((isStarlinkActive() || !isTauriRuntime()) && options?.directory === true) {
    return openRemoteDirectoryPicker({
      title: options.title,
      multiple: options.multiple === true,
      defaultPath: options.defaultPath,
    }) as Promise<OpenDialogReturn<T>>;
  }
  if (!isTauriRuntime()) {
    return pickBrowserFiles({
      multiple: options?.multiple === true,
      filters: options?.filters,
    }) as Promise<OpenDialogReturn<T>>;
  }
  return localOpen(options);
}

export function save(options?: SaveDialogOptions): Promise<string | null> {
  if (!isTauriRuntime()) {
    return Promise.resolve(createVirtualSavePath(options?.defaultPath));
  }
  return localSave(options);
}

export function confirm(body: string, options?: string | ConfirmDialogOptions): Promise<boolean> {
  if (!isTauriRuntime()) {
    const parsed = parseDialogOptions(options);
    return openWebDialog({
      kind: "confirm",
      title: parsed.title || "确认操作",
      body,
      okLabel: parsed.okLabel,
      cancelLabel: parsed.cancelLabel,
      tone: parsed.kind,
    });
  }
  return localConfirm(body, options);
}

export function ask(body: string, options?: string | ConfirmDialogOptions): Promise<boolean> {
  if (!isTauriRuntime()) {
    return confirm(body, options);
  }
  return localAsk(body, options);
}

export async function message(body: string, options?: string | MessageDialogOptions): Promise<void> {
  if (!isTauriRuntime()) {
    const parsed = parseDialogOptions(options);
    await openWebDialog({
      kind: "message",
      title: parsed.title || "提示",
      body,
      okLabel: parsed.okLabel,
      cancelLabel: parsed.cancelLabel,
      tone: parsed.kind,
    });
    return;
  }
  await localMessage(body, options);
}

export { openDialog as open };
