/**
 * `@tauri-apps/plugin-dialog` 的 Starlink 版本。
 *
 * 只有「选目录」需要落到目标机：本机原生对话框选出来的是 A 的路径，对 B 毫无意义。
 * 文件选择（聊天附件等）仍留在 A 本机，配合留在 A 的 `read_local_attachment`
 * 把内容以 base64 发给目标机，体验与本地一致。
 */
import {
  ask,
  confirm,
  message,
  open,
  save,
  type ConfirmDialogOptions,
  type DialogFilter,
  type MessageDialogOptions,
  type OpenDialogOptions,
  type OpenDialogReturn,
  type SaveDialogOptions,
} from "@tauri-apps/plugin-dialog";
import { isStarlinkActive, openRemoteDirectoryPicker } from "./bridge";

export { ask, confirm, message, save };
export type { ConfirmDialogOptions, DialogFilter, MessageDialogOptions, OpenDialogOptions, OpenDialogReturn, SaveDialogOptions };

export function openDialog<T extends OpenDialogOptions>(options?: T): Promise<OpenDialogReturn<T>> {
  if (isStarlinkActive() && options?.directory === true) {
    return openRemoteDirectoryPicker({
      title: options.title,
      multiple: options.multiple === true,
      defaultPath: options.defaultPath,
    }) as Promise<OpenDialogReturn<T>>;
  }
  return open(options);
}

export { openDialog as open };
