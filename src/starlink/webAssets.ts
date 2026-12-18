/**
 * Web Starlink 远端图片资源加载器：
 *   - 优先使用 Service Worker 拦截 `./__starlink-asset/<encodedPath>`，直接复用现有 Starlink WS `asset` 帧返回图片响应；
 *   - 在不支持 SW 的环境（如局域网明文 HTTP 或首次加载未接管前）自动通过 DOM 图片失败/变更监听无缝回落为 Blob URL 缓存。
 */
import { publicStarlink } from "./env";
import { webStarlinkClient } from "./webClient";

const ASSET_MARKER = "__starlink-asset/";
// A file-backed sandbox has no HTTP base URL. Never request a private path
// from the network while the authenticated image bridge prepares the Blob.
const PLACEHOLDER = "data:image/gif;base64,R0lGODlhAQABAAD/ACwAAAAAAQABAAACADs=#";
const MAX_BLOB_CACHE = 128;

const blobUrlCache = new Map<string, string>();
const inflightBlob = new Map<string, Promise<string>>();

export function extractStarlinkAssetPath(src: string): string | null {
  if (!src.startsWith("./" + ASSET_MARKER) && !src.startsWith(PLACEHOLDER + ASSET_MARKER)) return null;
  const idx = src.indexOf(ASSET_MARKER);
  if (idx < 0) return null;
  const encoded = src.slice(idx + ASSET_MARKER.length).split(/[?#]/)[0];
  if (!encoded) return null;
  try {
    return decodeURIComponent(encoded);
  } catch {
    return encoded;
  }
}

export function webConvertFileSrc(filePath: string): string {
  if (!filePath) return "";
  if (/^(?:data:|blob:|https?:)/i.test(filePath)) return filePath;
  const cached = blobUrlCache.get(filePath);
  if (cached) return cached;
  return `${publicStarlink() ? PLACEHOLDER : "./"}${ASSET_MARKER}${encodeURIComponent(filePath)}`;
}

export function resolveWebAssetBlobUrl(filePath: string): Promise<string> {
  const cached = blobUrlCache.get(filePath);
  if (cached) return Promise.resolve(cached);
  const running = inflightBlob.get(filePath);
  if (running) return running;
  const promise = webStarlinkClient
    .requestAsset(filePath)
    .then(({ mime, bytes }) => {
      const copy = new Uint8Array(bytes.byteLength);
      copy.set(bytes);
      const url = URL.createObjectURL(new Blob([copy.buffer], { type: mime }));
      if (blobUrlCache.size >= MAX_BLOB_CACHE) {
        const oldestKey = blobUrlCache.keys().next().value;
        if (oldestKey) {
          const oldestUrl = blobUrlCache.get(oldestKey);
          blobUrlCache.delete(oldestKey);
          if (oldestUrl) URL.revokeObjectURL(oldestUrl);
        }
      }
      blobUrlCache.set(filePath, url);
      return url;
    })
    .finally(() => {
      inflightBlob.delete(filePath);
    });
  inflightBlob.set(filePath, promise);
  return promise;
}

export function clearWebAssetCache(): void {
  for (const url of blobUrlCache.values()) {
    URL.revokeObjectURL(url);
  }
  blobUrlCache.clear();
  inflightBlob.clear();
}

let installed = false;

function hydrateImageElement(img: HTMLImageElement): void {
  const src = img.getAttribute("src") || "";
  const path = extractStarlinkAssetPath(src);
  if (!path || img.dataset.slAssetPending === path) return;
  const cached = blobUrlCache.get(path);
  if (cached) {
    img.src = cached;
    return;
  }
  if (!webStarlinkClient.isActive()) return;
  img.dataset.slAssetPending = path;
  void resolveWebAssetBlobUrl(path)
    .then((blobUrl) => {
      if (img.dataset.slAssetPending === path) {
        delete img.dataset.slAssetPending;
        if (img.getAttribute("src") === src) img.src = blobUrl;
      }
    })
    .catch(() => {
      if (img.dataset.slAssetPending === path) delete img.dataset.slAssetPending;
    });
}

function scanImages(node: Node): void {
  if (node instanceof HTMLImageElement) {
    hydrateImageElement(node);
    return;
  }
  if (node instanceof Element) {
    node.querySelectorAll("img").forEach((img) => hydrateImageElement(img));
  }
}

export function installWebAssetBridge(): void {
  if (installed || typeof window === "undefined") return;
  installed = true;

  // 1) 注册轻量 Service Worker（HTTPS / localhost 下生效），直接拦截 __starlink-asset/
  const sw = !publicStarlink() && "serviceWorker" in navigator ? navigator.serviceWorker : undefined;
  if (sw) {
    sw.addEventListener("message", (event) => {
      const data = event.data as { type?: string; path?: string } | null;
      const port = event.ports?.[0];
      if (!data || data.type !== "starlink:asset" || typeof data.path !== "string" || !port) return;
      void webStarlinkClient
        .requestAsset(data.path)
        .then(({ mime, bytes }) => {
          const copy = new Uint8Array(bytes.byteLength);
          copy.set(bytes);
          port.postMessage({ ok: true, mime, buffer: copy.buffer }, [copy.buffer]);
        })
        .catch((error) => {
          port.postMessage({ ok: false, error: error instanceof Error ? error.message : String(error) });
        });
    });
    void sw.register("./starlink-sw.js").catch(() => {
      // 局域网明文 HTTP 或开发环境未启用 SW 时自动走下方 Blob 回落，无需报错。
    });
  }

  // 2) 首次加载或无 SW 时用 Blob URL 回落。SW 接管后只在加载失败时重试。
  if (typeof document !== "undefined") {
    document.addEventListener(
      "error",
      (event) => {
        if (event.target instanceof HTMLImageElement) {
          hydrateImageElement(event.target);
        }
      },
      true,
    );
    const observer = new MutationObserver((records) => {
      for (const record of records) {
        if (record.type === "attributes" && record.target instanceof HTMLImageElement) {
          hydrateImageElement(record.target);
        } else if (record.type === "childList") {
          record.addedNodes.forEach(scanImages);
        }
      }
    });
    const startObserve = () => {
      if (sw?.controller) return;
      if (!document.body) return;
      observer.observe(document.body, {
        childList: true,
        subtree: true,
        attributes: true,
        attributeFilter: ["src"],
      });
      scanImages(document.body);
    };
    sw?.addEventListener("controllerchange", () => {
      if (sw.controller) observer.disconnect();
      else startObserve();
    });
    if (document.body) startObserve();
    else document.addEventListener("DOMContentLoaded", startObserve, { once: true });
  }
}
