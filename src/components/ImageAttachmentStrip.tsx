import { convertFileSrc } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { blobToNormalizedAttachment, guessMimeTypeFromName } from "../attachmentNormalize";
import { api, fileUriPath } from "../ipc";
import { extractTransferFiles, hasDataTransferFiles, MAX_ATTACHMENT_BYTES } from "../pasteAttachments";
import { isStarlinkActive } from "../starlink/bridge";
import { isTauriRuntime } from "../starlink/env";
import { isVirtualFilePath } from "../starlink/webFiles";
import { showToast } from "../store";
import type { PromptImage } from "../types";
import { botFileDropTarget, isFileDropBlocked, workspaceFileDropTarget } from "../utils";
import { IconFile, IconX } from "./icons";

export function fileToAttachment(f: File): Promise<PromptImage> {
  return blobToNormalizedAttachment(
    f,
    f.name || (f.type.startsWith("image/") ? "粘贴的图片" : "粘贴的文件"),
  );
}

function fileName(path: string) {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

function guessMimeType(name: string) {
  return guessMimeTypeFromName(name);
}

function pathToFileUri(path: string) {
  const normalized = path.replace(/\\/g, "/");
  const withSlash = normalized.startsWith("/") ? normalized : `/${normalized}`;
  return `file://${encodeURI(withSlash)}`;
}

export function attachmentPreviewSrc(image: PromptImage) {
  return image.data
    ? `data:${image.mimeType};base64,${image.data}`
    : convertFileSrc(fileUriPath(image.uri ?? ""));
}

// 附件进输入框时就预解码：发送后气泡首帧即拿到尺寸和位图，不必先等解码再提交
// （等待期间输入框收起、旧画面下移，消息随后才出现，表现为发送后画面闪一下）。
// ponytail: 只留最近 8 张；更大批量的附件回退到气泡自己解码。
const warmImages = new Map<string, HTMLImageElement>();
const decodedImages = new WeakSet<HTMLImageElement>();

export function prewarmAttachmentImages(images: PromptImage[]) {
  for (const image of images) {
    if (!image.mimeType.startsWith("image/")) continue;
    const src = attachmentPreviewSrc(image);
    if (warmImages.has(src)) continue;
    const el = new Image();
    el.src = src;
    el.decode().then(() => decodedImages.add(el), () => { if (warmImages.get(src) === el) warmImages.delete(src); });
    warmImages.set(src, el);
    if (warmImages.size > 8) warmImages.delete(warmImages.keys().next().value!);
  }
}

/** 取走已解码完成的预热图片，所有权交给调用方。 */
export function takeWarmImage(src: string): HTMLImageElement | undefined {
  const el = warmImages.get(src);
  if (!el || !decodedImages.has(el)) return undefined;
  warmImages.delete(src);
  return el;
}

export const ATTACHMENTS_READING_MESSAGE = "附件读取中，请稍候再发送";

/** 附件状态：粘贴/选择文件/HTML5 拖入走 base64，Tauri 原生拖入按配置走路径或内嵌读取。 */
export function createImageAttachments(
  options: {
    enableFileDrop?: boolean;
    /** 最前层（如弹窗）独占拖放：忽略全局 fileDropBlocked，由自己接管文件拖入。 */
    dropIgnoresBlock?: boolean;
    /** 仅当 Tauri 原生拖放坐标落在该容器内时接收（用于 Bot 分屏等局部落区）。 */
    dropTarget?: () => Element | null | undefined;
    /** 拖入本地路径时强制经 readLocalAttachment 读为内嵌 base64（复用校验并兼容远控/预览）。 */
    inlineFileDrop?: boolean;
    /** 最大附件数量上限（可选；未设置时沿用无数量上限行为）。 */
    maxCount?: number;
    /** 当前处于发送/上传中等状态时返回提示文案，阻止新增并明确提示，不静默失败。 */
    busyMessage?: () => string | null | undefined;
    /** WebView2 下 JS clipboardData 无文件且无纯文本时，兜底读取原生剪贴板文件路径/位图截图。 */
    nativeClipboardFallback?: boolean;
  } = {},
) {
  const [images, setImages] = createSignal<PromptImage[]>([]);
  const [nativeDragging, setNativeDragging] = createSignal(false);
  const [htmlDragging, setHtmlDragging] = createSignal(false);
  const [reading, setReading] = createSignal(false);
  let disposed = false;
  let pendingReads = 0;
  let pendingOperations = 0;
  let readEpoch = 0;
  let dragDepth = 0;
  const updateReading = () => setReading(pendingReads > 0 || pendingOperations > 0);
  const readCurrent = (epoch: number) => !disposed && epoch === readEpoch;
  const cancelPendingReads = () => {
    if (pendingReads === 0 && pendingOperations === 0) return;
    // Replacing a draft (including switching sessions) must not let an
    // obsolete async read append to its replacement. Cancel visibly rather
    // than send a partial draft or attach the bytes to another conversation.
    readEpoch++;
    pendingReads = 0;
    pendingOperations = 0;
    updateReading();
    showToast("已取消尚未读取完成的附件，请重新添加");
  };
  onCleanup(() => {
    cancelPendingReads();
    disposed = true;
  });

  const dragging = () => nativeDragging() || htmlDragging();
  const add = (next: PromptImage[]) => {
    prewarmAttachmentImages(next);
    setImages((prev) => [...prev, ...next]);
  };

  const checkBusy = () => {
    const busy = options.busyMessage?.();
    if (!busy) return false;
    showToast(busy);
    return true;
  };

  const applyCountLimit = <T,>(items: T[]) => {
    if (typeof options.maxCount !== "number" || options.maxCount < 0) {
      return { accepted: items, overLimit: 0, atCap: false };
    }
    const remaining = Math.max(0, options.maxCount - images().length - pendingReads);
    if (remaining === 0) {
      return { accepted: [] as T[], overLimit: items.length, atCap: true };
    }
    if (items.length > remaining) {
      return { accepted: items.slice(0, remaining), overLimit: items.length - remaining, atCap: false };
    }
    return { accepted: items, overLimit: 0, atCap: false };
  };

  const addFiles = async (
    files: File[],
    rejected: { oversized?: number; directories?: number } = {},
  ) => {
    const oversized = rejected.oversized ?? 0;
    const directories = rejected.directories ?? 0;
    if (files.length === 0 && oversized === 0 && directories === 0) return;
    if (checkBusy()) return;

    const notices: string[] = [];
    if (oversized > 0) {
      notices.push(`附件过大：单个文件不能超过 ${MAX_ATTACHMENT_BYTES / 1024 / 1024}MB`);
    }
    if (directories > 0) {
      notices.push("只能选择文件作为附件");
    }

    const { accepted, overLimit, atCap } = applyCountLimit(files);
    if (atCap && files.length > 0 && typeof options.maxCount === "number") {
      notices.unshift(`附件数量已达上限（最多 ${options.maxCount} 个）`);
      showToast(notices.join("；"));
      return;
    }
    if (overLimit > 0 && typeof options.maxCount === "number") {
      notices.push(`最多添加 ${options.maxCount} 个附件，已忽略超出部分`);
    }

    if (accepted.length > 0) {
      const epoch = readEpoch;
      pendingReads += accepted.length;
      updateReading();
      try {
        const added: PromptImage[] = [];
        const failed: string[] = [];
        for (const file of accepted) {
          if (!readCurrent(epoch)) return;
          try {
            added.push(await fileToAttachment(file));
          } catch (error) {
            const label = file.name || (file.type.startsWith("image/") ? "粘贴的图片" : "粘贴的文件");
            failed.push(`${label}（${error instanceof Error ? error.message : String(error)}）`);
          }
        }
        if (!readCurrent(epoch)) return;
        if (added.length > 0) add(added);
        if (failed.length > 0) notices.push(`部分附件读取失败：${failed.join("；")}`);
      } finally {
        if (readCurrent(epoch)) {
          pendingReads = Math.max(0, pendingReads - accepted.length);
          updateReading();
        }
      }
    }

    if (!disposed && notices.length > 0) showToast(notices.join("；"));
  };

  const readPathsInline = async (paths: string[]) => {
    if (paths.length === 0) return;
    if (checkBusy()) return;

    const { accepted, overLimit, atCap } = applyCountLimit(paths);
    if (atCap && typeof options.maxCount === "number") {
      showToast(`附件数量已达上限（最多 ${options.maxCount} 个）`);
      return;
    }

    const notices: string[] = [];
    if (overLimit > 0 && typeof options.maxCount === "number") {
      notices.push(`最多添加 ${options.maxCount} 个附件，已忽略超出部分`);
    }

    const epoch = readEpoch;
    pendingReads += accepted.length;
    updateReading();
    try {
      const added: PromptImage[] = [];
      const failed: string[] = [];
      for (const path of accepted) {
        if (!readCurrent(epoch)) return;
        try {
          added.push(await api.readLocalAttachment(path));
        } catch (error) {
          failed.push(`${fileName(path)}（${error instanceof Error ? error.message : String(error)}）`);
        }
      }
      if (!readCurrent(epoch)) return;
      if (added.length > 0) add(added);
      if (failed.length > 0) notices.push(`部分附件读取失败：${failed.join("；")}`);
    } finally {
      if (readCurrent(epoch)) {
        pendingReads = Math.max(0, pendingReads - accepted.length);
        updateReading();
      }
    }

    if (!disposed && notices.length > 0) showToast(notices.join("；"));
  };

  const addClipboardImage = (img: PromptImage) => {
    if (checkBusy()) return;
    if (typeof img.size === "number" && img.size > MAX_ATTACHMENT_BYTES) {
      showToast(`附件过大：单个文件不能超过 ${MAX_ATTACHMENT_BYTES / 1024 / 1024}MB`);
      return;
    }
    const { accepted, atCap } = applyCountLimit([img]);
    if (atCap && typeof options.maxCount === "number") {
      showToast(`附件数量已达上限（最多 ${options.maxCount} 个）`);
      return;
    }
    if (accepted.length > 0) add(accepted);
  };

  // 剪贴板里的文件都作为附件：图片随消息内嵌，其它文件由后端落成本机临时文件交给模型。
  const onPaste = (e: ClipboardEvent) => {
    const { files, oversized, directories } = extractTransferFiles(e.clipboardData);
    if (files.length > 0 || oversized > 0 || directories > 0) {
      e.preventDefault();
      void addFiles(files, { oversized, directories });
      return;
    }
    if (!options.nativeClipboardFallback) return;

    let plainText = "";
    try {
      plainText = e.clipboardData?.getData("text/plain") ?? "";
    } catch {
      plainText = "";
    }
    if (plainText) return;

    if (checkBusy()) return;
    const epoch = readEpoch;
    pendingOperations++;
    updateReading();
    void (async () => {
      try {
        try {
          const paths = await api.clipboardFilePaths();
          if (!readCurrent(epoch)) return;
          if (Array.isArray(paths) && paths.length > 0) {
            await addPaths(paths);
            return;
          }
        } catch {
          // 忽略原生剪贴板路径探测异常，继续尝试位图截图
        }
        if (!readCurrent(epoch)) return;
        try {
          const img = await api.clipboardImage();
          if (!readCurrent(epoch)) return;
          if (img && typeof img === "object" && (img.data || img.uri)) {
            addClipboardImage(img);
          }
        } catch {
          // 忽略原生剪贴板图片探测异常
        }
      } finally {
        if (readCurrent(epoch)) {
          pendingOperations--;
          updateReading();
        }
      }
    })();
  };

  const addPaths = async (paths: string[]) => {
    if (paths.length === 0) return;
    // Starlink（网页/桌面远控）、浏览器虚拟句柄或 Bot 内嵌模式必须在本机读取为 base64 data，
    // 否则目标机无法访问发起端路径，会导致预览裂图或退化成纯文本路径附件。
    const mustInline = options.inlineFileDrop || !isTauriRuntime() || isStarlinkActive() || paths.some(isVirtualFilePath);
    if (mustInline) {
      await readPathsInline(paths);
      return;
    }
    if (checkBusy()) return;
    const { accepted, overLimit, atCap } = applyCountLimit(paths);
    if (atCap && typeof options.maxCount === "number") {
      showToast(`附件数量已达上限（最多 ${options.maxCount} 个）`);
      return;
    }
    const next = accepted.map((path) => {
      const name = fileName(path);
      return {
        name,
        mimeType: guessMimeType(name),
        uri: pathToFileUri(path),
      };
    });
    if (next.length > 0) add(next);
    if (overLimit > 0 && typeof options.maxCount === "number") {
      showToast(`最多添加 ${options.maxCount} 个附件，已忽略超出部分`);
    }
  };

  const resetHtmlDrag = () => {
    dragDepth = 0;
    setHtmlDragging(false);
  };

  const onDragEnter = (e: DragEvent) => {
    if (!options.enableFileDrop) return;
    if (isFileDropBlocked() && !options.dropIgnoresBlock) return;
    if (!hasDataTransferFiles(e.dataTransfer)) return;
    e.preventDefault();
    dragDepth += 1;
    setHtmlDragging(true);
  };

  const onDragOver = (e: DragEvent) => {
    if (!options.enableFileDrop) return;
    if (isFileDropBlocked() && !options.dropIgnoresBlock) return;
    if (!hasDataTransferFiles(e.dataTransfer)) return;
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
    if (!htmlDragging()) setHtmlDragging(true);
  };

  const onDragLeave = (e: DragEvent) => {
    if (!htmlDragging() && dragDepth === 0) return;
    dragDepth = Math.max(0, dragDepth - 1);
    const current = e.currentTarget as HTMLElement | null;
    const related = e.relatedTarget as Node | null;
    if (dragDepth === 0 || (current && related && !current.contains(related))) {
      resetHtmlDrag();
    }
  };

  const onDrop = (e: DragEvent) => {
    const blocked = isFileDropBlocked() && !options.dropIgnoresBlock;
    const hasFiles = hasDataTransferFiles(e.dataTransfer);
    resetHtmlDrag();
    if (!options.enableFileDrop || blocked || !hasFiles) return;
    e.preventDefault();
    e.stopPropagation();
    const { files, oversized, directories } = extractTransferFiles(e.dataTransfer);
    void addFiles(files, { oversized, directories });
  };

  onSettled(() => {
    if (!options.enableFileDrop) return;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    window.addEventListener("dragend", resetHtmlDrag);
    try {
      void getCurrentWebview()
        .onDragDropEvent((event) => {
          const payload = event.payload;
          if (payload.type === "leave") {
            setNativeDragging(false);
            return;
          }
          if (isFileDropBlocked() && !options.dropIgnoresBlock) {
            setNativeDragging(false);
            return;
          }
          if (options.dropTarget) {
            const target = options.dropTarget();
            const hit = target
              ? document.elementFromPoint(
                  payload.position.x / window.devicePixelRatio,
                  payload.position.y / window.devicePixelRatio,
                )
              : null;
            const matched = Boolean(
              target && hit && target.contains(hit) && !hit.closest(".bot-panel.bot-collapsed"),
            );
            if (!matched) {
              setNativeDragging(false);
              return;
            }
          } else if (!options.dropIgnoresBlock) {
            if (workspaceFileDropTarget(payload.position) || botFileDropTarget(payload.position)) {
              setNativeDragging(false);
              return;
            }
          }
          if (payload.type === "enter" || payload.type === "over") {
            setNativeDragging(true);
          } else if (payload.type === "drop") {
            setNativeDragging(false);
            void addPaths(payload.paths);
          } else {
            setNativeDragging(false);
          }
        })
        .then((fn) => {
          if (cancelled) fn();
          else unlisten = fn;
        })
        .catch(() => setNativeDragging(false));
    } catch {
      setNativeDragging(false);
    }
    return () => {
      cancelled = true;
      window.removeEventListener("dragend", resetHtmlDrag);
      unlisten?.();
    };
  });

  const remove = (index: number) =>
    setImages((prev) => prev.filter((_, i) => i !== index));
  const clear = () => {
    cancelPendingReads();
    setImages([]);
  };
  /** 用已有附件初始化（编辑历史消息时复制一份，避免引用 store 节点） */
  const set = (imgs: PromptImage[]) => {
    cancelPendingReads();
    prewarmAttachmentImages(imgs);
    setImages(imgs.map((img) => ({ ...img })));
  };

  /** 通过系统文件对话框选择本地文件，读取为内嵌附件（不限图片类型）。 */
  const pickFiles = async () => {
    if (checkBusy()) return;
    const epoch = readEpoch;
    pendingOperations++;
    updateReading();
    try {
      const picked = await openDialog({ multiple: true, title: "选择要附加的文件" });
      if (!readCurrent(epoch)) return;
      const paths = (Array.isArray(picked) ? picked : picked ? [picked] : []).filter(
        (item): item is string => typeof item === "string" && item.length > 0,
      );
      await readPathsInline(paths);
    } catch (error) {
      if (readCurrent(epoch)) showToast(`附件选择失败：${String(error)}`);
    } finally {
      if (readCurrent(epoch)) {
        pendingOperations--;
        updateReading();
      }
    }
  };

  return {
    images,
    dragging,
    reading,
    onPaste,
    onDragEnter,
    onDragOver,
    onDragLeave,
    onDrop,
    remove,
    clear,
    set,
    pickFiles,
    addPaths,
    addFiles,
    add,
  };
}

export function ImageAttachmentStrip(props: {
  images: PromptImage[];
  onRemove: (index: number) => void;
}) {
  return (
    <Show when={props.images.length > 0}>
      <div class="image-strip">
        <For each={props.images}>
          {(image, index) => (
            <div class={{ "image-chip": true, "file-chip": !image.mimeType.startsWith("image/") }} title={image.name}>
              <Show
                when={image.mimeType.startsWith("image/")}
                fallback={
                  <>
                    <IconFile size={22} />
                    <span>{image.name}</span>
                  </>
                }
              >
                <img
                  src={attachmentPreviewSrc(image)}
                  alt={image.name}
                  draggable="false"
                />
              </Show>
              <button
                class="image-remove"
                title="移除附件"
                onClick={() => props.onRemove(index())}
              >
                <IconX size={12} />
              </button>
            </div>
          )}
        </For>
      </div>
    </Show>
  );
}
