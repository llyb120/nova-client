/** 单个附件上限，与后端 read_local_attachment 相同：超限不读进内存，免得卡住界面和会话文件。 */
export const MAX_ATTACHMENT_BYTES = 20 * 1024 * 1024;

type DataTransferItemWithEntry = DataTransferItem & {
  webkitGetAsEntry?: () => { isDirectory?: boolean } | null;
};

/** 仅在拖拽/剪贴板载荷包含文件时返回 true，避免拦截文本选中拖拽或标签页内部排序。 */
export function hasDataTransferFiles(data: DataTransfer | null | undefined): boolean {
  if (!data) return false;
  if (data.types) {
    for (let index = 0; index < data.types.length; index++) {
      if (data.types[index] === "Files") return true;
    }
  }
  if (data.items) {
    for (let index = 0; index < data.items.length; index++) {
      if (data.items[index]?.kind === "file") return true;
    }
  }
  return (data.files?.length ?? 0) > 0;
}

/** 剪贴板里可以作为附件的文件：图片和其他文件都算；超上限的只计数，由调用方提示。 */
export function clipboardFiles(items: ArrayLike<DataTransferItem>): { files: File[]; oversized: number } {
  const files: File[] = [];
  let oversized = 0;
  for (let index = 0; index < items.length; index++) {
    const item = items[index];
    if (item.kind !== "file") continue;
    const file = item.getAsFile();
    if (!file) continue;
    if (file.size > MAX_ATTACHMENT_BYTES) oversized += 1;
    else files.push(file);
  }
  return { files, oversized };
}

/**
 * 统一从 DataTransfer（paste 或 drop）提取附件文件：
 * 优先读取 items（支持识别文件夹条目并避免与 files 重复），当 items 无文件项时回退读取 files。
 */
export function extractTransferFiles(
  data: Pick<DataTransfer, "items" | "files"> | null | undefined,
): { files: File[]; oversized: number; directories: number } {
  const files: File[] = [];
  let oversized = 0;
  let directories = 0;
  if (!data) return { files, oversized, directories };

  const items = data.items;
  if (items && items.length > 0) {
    for (let index = 0; index < items.length; index++) {
      const item = items[index] as DataTransferItemWithEntry | undefined;
      if (!item || item.kind !== "file") continue;
      let isDirectory = false;
      try {
        isDirectory = item.webkitGetAsEntry?.()?.isDirectory === true;
      } catch {
        isDirectory = false;
      }
      if (isDirectory) {
        directories += 1;
        continue;
      }
      const file = item.getAsFile();
      if (!file) continue;
      if (file.size > MAX_ATTACHMENT_BYTES) oversized += 1;
      else files.push(file);
    }
  }

  if (files.length === 0 && oversized === 0 && directories === 0 && data.files && data.files.length > 0) {
    for (let index = 0; index < data.files.length; index++) {
      const file = data.files[index];
      if (!file) continue;
      if (file.size > MAX_ATTACHMENT_BYTES) oversized += 1;
      else files.push(file);
    }
  }

  return { files, oversized, directories };
}
