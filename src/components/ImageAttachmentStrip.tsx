import { convertFileSrc } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { blobToNormalizedAttachment, guessMimeTypeFromName } from "../attachmentNormalize";
import { api, fileUriPath } from "../ipc";
import { clipboardFiles, MAX_ATTACHMENT_BYTES } from "../pasteAttachments";
import { isStarlinkActive } from "../starlink/bridge";
import { isTauriRuntime } from "../starlink/env";
import { isVirtualFilePath } from "../starlink/webFiles";
import { showToast } from "../store";
import type { PromptImage } from "../types";
import { isFileDropBlocked, workspaceFileDropTarget } from "../utils";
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

/** 附件状态：粘贴/选择文件走 base64，拖入文件走 Tauri file path。 */
export function createImageAttachments(
  options: {
    enableFileDrop?: boolean;
    /** 最前层（如弹窗）独占拖放：忽略全局 fileDropBlocked，由自己接管文件拖入。 */
    dropIgnoresBlock?: boolean;
  } = {},
) {
  const [images, setImages] = createSignal<PromptImage[]>([]);
  const add = (next: PromptImage[]) => {
    prewarmAttachmentImages(next);
    setImages((prev) => [...prev, ...next]);
  };
  const [dragging, setDragging] = createSignal(false);

  // 剪贴板里的文件都作为附件：图片随消息内嵌，其它文件由后端落成本机临时文件交给模型。
  const onPaste = (e: ClipboardEvent) => {
    const { files, oversized } = clipboardFiles(e.clipboardData?.items ?? []);
    if (files.length === 0 && oversized === 0) return;
    e.preventDefault();
    if (oversized > 0) showToast(`附件过大：单个文件不能超过 ${MAX_ATTACHMENT_BYTES / 1024 / 1024}MB`);
    if (files.length > 0) void Promise.all(files.map(fileToAttachment)).then(add);
  };

  const addPaths = async (paths: string[]) => {
    if (paths.length === 0) return;
    // Starlink（网页/桌面远控）或浏览器虚拟句柄必须在本机读取为 base64 data，
    // 否则目标机无法访问发起端路径，会导致预览裂图或退化成纯文本路径附件。
    const mustInline = !isTauriRuntime() || isStarlinkActive() || paths.some(isVirtualFilePath);
    if (mustInline) {
      const added: PromptImage[] = [];
      const failed: string[] = [];
      for (const path of paths) {
        try {
          added.push(await api.readLocalAttachment(path));
        } catch (error) {
          failed.push(`${fileName(path)}（${error instanceof Error ? error.message : String(error)}）`);
        }
      }
      if (added.length > 0) add(added);
      if (failed.length > 0) showToast(`部分附件读取失败：${failed.join("；")}`);
      return;
    }
    const next = paths.map((path) => {
      const name = fileName(path);
      return {
        name,
        mimeType: guessMimeType(name),
        uri: pathToFileUri(path),
      };
    });
    if (next.length > 0) add(next);
  };

  onSettled(() => {
    if (!options.enableFileDrop) return;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    try {
      void getCurrentWebview()
        .onDragDropEvent((event) => {
          if (!options.dropIgnoresBlock && event.payload.type !== "leave" && workspaceFileDropTarget(event.payload.position)) {
            setDragging(false);
            return;
          }
          if (isFileDropBlocked() && !options.dropIgnoresBlock) {
            if (event.payload.type === "drop" || event.payload.type === "leave") {
              setDragging(false);
            }
            return;
          }
          if (event.payload.type === "enter" || event.payload.type === "over") {
            setDragging(true);
          } else if (event.payload.type === "drop") {
            setDragging(false);
            void addPaths(event.payload.paths);
          } else {
            setDragging(false);
          }
        })
        .then((fn) => {
          if (cancelled) fn();
          else unlisten = fn;
        })
        .catch(() => setDragging(false));
    } catch {
      setDragging(false);
    }
    return () => {
      cancelled = true;
      unlisten?.();
    };
  });

  const remove = (index: number) =>
    setImages((prev) => prev.filter((_, i) => i !== index));
  const clear = () => setImages([]);
  /** 用已有附件初始化（编辑历史消息时复制一份，避免引用 store 节点） */
  const set = (imgs: PromptImage[]) => {
    prewarmAttachmentImages(imgs);
    setImages(imgs.map((img) => ({ ...img })));
  };

  /** 通过系统文件对话框选择本地文件，读取为内嵌附件（不限图片类型）。 */
  const pickFiles = async () => {
    const picked = await openDialog({ multiple: true, title: "选择要附加的文件" });
    const paths = (Array.isArray(picked) ? picked : picked ? [picked] : []).filter(
      (item): item is string => typeof item === "string" && item.length > 0,
    );
    if (paths.length === 0) return;
    const added: PromptImage[] = [];
    const failed: string[] = [];
    for (const path of paths) {
      try {
        added.push(await api.readLocalAttachment(path));
      } catch (error) {
        failed.push(`${fileName(path)}（${error instanceof Error ? error.message : String(error)}）`);
      }
    }
    if (added.length > 0) add(added);
    if (failed.length > 0) showToast(`部分附件读取失败：${failed.join("；")}`);
  };

  return { images, dragging, onPaste, remove, clear, set, pickFiles, addPaths, add };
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
