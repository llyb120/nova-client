import type { PromptImage } from "./types";

const CANONICAL_IMAGE_EXTS: Record<string, { preferred: string; allowed: string[] }> = {
  "image/png": { preferred: "png", allowed: ["png"] },
  "image/jpeg": { preferred: "jpg", allowed: ["jpg", "jpeg"] },
  "image/gif": { preferred: "gif", allowed: ["gif"] },
  "image/webp": { preferred: "webp", allowed: ["webp"] },
  "image/bmp": { preferred: "bmp", allowed: ["bmp"] },
  "image/tiff": { preferred: "tiff", allowed: ["tif", "tiff"] },
  "image/svg+xml": { preferred: "svg", allowed: ["svg"] },
};

const KNOWN_IMAGE_EXTS = new Set([
  "png",
  "jpg",
  "jpeg",
  "jfif",
  "gif",
  "webp",
  "bmp",
  "tif",
  "tiff",
  "svg",
  "svg+xml",
  "heic",
  "heif",
  "avif",
  "ico",
]);

const NON_IMAGE_TEXT_EXTS = new Set([
  "txt",
  "md",
  "markdown",
  "html",
  "htm",
  "xml",
  "css",
  "js",
  "mjs",
  "cjs",
  "ts",
  "tsx",
  "jsx",
  "json",
  "yaml",
  "yml",
  "toml",
  "csv",
]);

const TRANSCODE_TO_JPEG_MIMES = new Set(["image/heic", "image/heif", "image/avif"]);

function fileNameExt(name: string): string {
  const slash = Math.max(name.lastIndexOf("/"), name.lastIndexOf("\\"));
  const base = slash >= 0 ? name.slice(slash + 1) : name;
  const dot = base.lastIndexOf(".");
  if (dot <= 0 || dot >= base.length - 1) return "";
  return base.slice(dot + 1).toLowerCase();
}

export function guessMimeTypeFromName(name: string): string {
  switch (fileNameExt(name)) {
    case "png":
      return "image/png";
    case "jpg":
    case "jpeg":
    case "jfif":
      return "image/jpeg";
    case "gif":
      return "image/gif";
    case "webp":
      return "image/webp";
    case "bmp":
      return "image/bmp";
    case "svg":
      return "image/svg+xml";
    case "tif":
    case "tiff":
      return "image/tiff";
    case "avif":
      return "image/avif";
    case "heic":
      return "image/heic";
    case "heif":
      return "image/heif";
    case "ico":
      return "image/x-icon";
    case "json":
      return "application/json";
    case "md":
    case "markdown":
      return "text/markdown";
    case "txt":
    case "js":
    case "ts":
    case "tsx":
    case "jsx":
      return "text/plain";
    case "html":
      return "text/html";
    case "css":
      return "text/css";
    case "pdf":
      return "application/pdf";
    case "zip":
      return "application/zip";
    default:
      return "application/octet-stream";
  }
}

function asciiAt(bytes: Uint8Array, offset: number, len: number): string {
  if (offset < 0 || offset + len > bytes.length) return "";
  let out = "";
  for (let i = 0; i < len; i++) out += String.fromCharCode(bytes[offset + i]);
  return out;
}

/** 按文件头魔数嗅探常见图片格式（覆盖手机相册无扩展名或 octet-stream 场景）。 */
export function sniffImageMimeFromBytes(
  bytes: Uint8Array,
  options?: { allowSvgText?: boolean },
): string | null {
  if (bytes.length >= 8
    && bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47
    && bytes[4] === 0x0d && bytes[5] === 0x0a && bytes[6] === 0x1a && bytes[7] === 0x0a) {
    return "image/png";
  }
  if (bytes.length >= 3 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) {
    return "image/jpeg";
  }
  if (bytes.length >= 6) {
    const head = asciiAt(bytes, 0, 6);
    if (head === "GIF87a" || head === "GIF89a") return "image/gif";
  }
  if (bytes.length >= 12 && asciiAt(bytes, 0, 4) === "RIFF" && asciiAt(bytes, 8, 4) === "WEBP") {
    return "image/webp";
  }
  if (bytes.length >= 2 && bytes[0] === 0x42 && bytes[1] === 0x4d) {
    return "image/bmp";
  }
  if (bytes.length >= 4 && (
    (bytes[0] === 0x49 && bytes[1] === 0x49 && bytes[2] === 0x2a && bytes[3] === 0x00)
    || (bytes[0] === 0x4d && bytes[1] === 0x4d && bytes[2] === 0x00 && bytes[3] === 0x2a)
  )) {
    return "image/tiff";
  }
  if (bytes.length >= 12 && asciiAt(bytes, 4, 4) === "ftyp") {
    const major = asciiAt(bytes, 8, 4).toLowerCase();
    const classifyBrand = (brand: string): string | null => {
      if (brand === "avif" || brand === "avis") return "image/avif";
      if (brand === "heic" || brand === "heix" || brand === "hevc" || brand === "hevx") return "image/heic";
      if (brand === "heif" || brand === "mif1" || brand === "msf1") return "image/heif";
      return null;
    };
    const majorHit = classifyBrand(major);
    if (majorHit) return majorHit;
    const boxSize = ((bytes[0] << 24) | (bytes[1] << 16) | (bytes[2] << 8) | bytes[3]) >>> 0;
    const end = Math.min(bytes.length, boxSize >= 16 ? boxSize : 64, 64);
    for (let offset = 16; offset + 4 <= end; offset += 4) {
      const hit = classifyBrand(asciiAt(bytes, offset, 4).toLowerCase());
      if (hit) return hit;
    }
  }
  if (options?.allowSvgText) {
    const slice = bytes.subarray(0, Math.min(bytes.length, 512));
    const head = new TextDecoder("utf-8", { fatal: false }).decode(slice).replace(/^\uFEFF/, "").trimStart();
    if (/^<svg[\s>/]/i.test(head) || (/^<\?xml\b/i.test(head) && /<svg[\s>/]/i.test(head))) {
      return "image/svg+xml";
    }
  }
  return null;
}

function canonicalizeRawMime(rawMime: string): string {
  const base = (rawMime || "").split(";")[0]?.trim().toLowerCase() ?? "";
  switch (base) {
    case "image/jpg":
    case "image/pjpeg":
    case "image/jfif":
      return "image/jpeg";
    case "image/x-png":
      return "image/png";
    case "image/tif":
      return "image/tiff";
    case "image/x-ms-bmp":
      return "image/bmp";
    case "image/heic-sequence":
      return "image/heic";
    case "image/heif-sequence":
      return "image/heif";
    default:
      return base;
  }
}

export function normalizeAttachmentMime(rawMime: string, name: string, bytes?: Uint8Array): string {
  const base = canonicalizeRawMime(rawMime);
  const generic = !base || base === "application/octet-stream" || base === "binary/octet-stream" || base === "image/*";
  const ext = fileNameExt(name);
  if (bytes && bytes.length > 0) {
    const allowSvgText = (generic || base === "image/svg+xml") && !NON_IMAGE_TEXT_EXTS.has(ext);
    const sniffed = sniffImageMimeFromBytes(bytes, { allowSvgText });
    if (sniffed) return sniffed;
  }
  if (!generic) return base;
  return guessMimeTypeFromName(name);
}

/**
 * 为图片附件确保文件名具备对应媒体格式的原生扩展名：
 * - 无扩展名（如 Android 相册 `1000012345`）或含非图片点号（如 `IMG.2026.12.20`）追加 `.jpg`/`.png`；
 * - 别名或不兼容扩展名（如 `.jfif` / `.HEIC` / `.svg+xml`）替换为规范扩展名；
 * - 避免落盘后被 CLI 当作普通文本附件路径发送。
 */
export function ensureImageAttachmentName(name: string, mimeType: string): string {
  const trimmed = (name || "").trim();
  const canonical = CANONICAL_IMAGE_EXTS[canonicalizeRawMime(mimeType)];
  if (!canonical) return trimmed || "attachment";
  if (!trimmed) return `image.${canonical.preferred}`;
  const dot = trimmed.lastIndexOf(".");
  if (dot > 0 && dot < trimmed.length - 1) {
    const ext = trimmed.slice(dot + 1).toLowerCase();
    if (canonical.allowed.includes(ext)) return trimmed;
    if (KNOWN_IMAGE_EXTS.has(ext)) {
      return `${trimmed.slice(0, dot)}.${canonical.preferred}`;
    }
  }
  return `${trimmed}.${canonical.preferred}`;
}

async function transcodeToJpegInBrowser(blob: Blob): Promise<Blob | null> {
  if (typeof document === "undefined") return null;
  let bitmap: ImageBitmap | null = null;
  let objectUrl: string | null = null;
  try {
    let source: CanvasImageSource;
    let width = 0;
    let height = 0;
    if (typeof createImageBitmap === "function") {
      try {
        bitmap = await createImageBitmap(blob);
        source = bitmap;
        width = bitmap.width;
        height = bitmap.height;
      } catch {
        bitmap = null;
      }
    }
    if (!width || !height) {
      if (typeof Image === "undefined" || typeof URL === "undefined" || typeof URL.createObjectURL !== "function") {
        return null;
      }
      objectUrl = URL.createObjectURL(blob);
      const img = new Image();
      img.src = objectUrl;
      await img.decode();
      source = img;
      width = img.naturalWidth;
      height = img.naturalHeight;
    }
    if (!width || !height) return null;
    const canvas = document.createElement("canvas");
    canvas.width = width;
    canvas.height = height;
    const ctx = canvas.getContext("2d");
    if (!ctx) return null;
    ctx.drawImage(source!, 0, 0, width, height);
    const out = await new Promise<Blob | null>((resolve) => {
      canvas.toBlob((result) => resolve(result), "image/jpeg", 0.92);
    });
    return out && out.size > 0 ? out : null;
  } catch {
    return null;
  } finally {
    bitmap?.close();
    if (objectUrl) URL.revokeObjectURL(objectUrl);
  }
}

function bytesToBase64Fallback(bytes: Uint8Array): string {
  const g = globalThis as { Buffer?: { from(input: Uint8Array): { toString(enc: string): string } } };
  if (g.Buffer) return g.Buffer.from(bytes).toString("base64");
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

function blobToBase64(blob: Blob, bytes?: Uint8Array): Promise<string> {
  if (typeof FileReader !== "undefined") {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => {
        const result = String(reader.result ?? "");
        const idx = result.indexOf(",");
        resolve(idx >= 0 ? result.slice(idx + 1) : result);
      };
      reader.onerror = () => reject(reader.error ?? new Error("读取附件失败"));
      reader.readAsDataURL(blob);
    });
  }
  if (bytes) return Promise.resolve(bytesToBase64Fallback(bytes));
  return blob.arrayBuffer().then((buf) => bytesToBase64Fallback(new Uint8Array(buf)));
}

async function readBlobHead(blob: Blob, limit = 512): Promise<Uint8Array> {
  const headBlob = blob.slice(0, limit);
  if (typeof headBlob.arrayBuffer === "function") {
    return new Uint8Array(await headBlob.arrayBuffer());
  }
  const b64 = await blobToBase64(headBlob);
  const raw = atob(b64);
  const out = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i++) out[i] = raw.charCodeAt(i);
  return out;
}

/**
 * 统一读取浏览器 Blob/File 为规范化 PromptImage：
 * 1) 嗅探文件头魔数识别真实图片类型（修复手机相册无扩展名 / octet-stream）；
 * 2) 若为 HEIC/HEIF/AVIF 且浏览器可解码（如 iOS Safari 原生支持 HEIC），转码为 JPEG 供视觉模型与 CLI 原生粘贴；
 * 3) 补齐/规范图片文件名扩展名。
 */
export async function blobToNormalizedAttachment(
  blob: Blob,
  rawName?: string,
): Promise<PromptImage> {
  const initialName = (rawName ?? (blob instanceof File ? blob.name : "")).trim();
  const head = await readBlobHead(blob);
  let mimeType = normalizeAttachmentMime(blob.type || "", initialName, head);
  let finalBlob = blob;

  if (TRANSCODE_TO_JPEG_MIMES.has(mimeType)) {
    const converted = await transcodeToJpegInBrowser(blob);
    if (converted) {
      finalBlob = converted;
      mimeType = "image/jpeg";
    }
  }

  const data = await blobToBase64(finalBlob);
  const fallbackName = mimeType.startsWith("image/") ? "image" : "附件";
  const name = ensureImageAttachmentName(initialName || fallbackName, mimeType);
  return {
    name,
    mimeType,
    data,
    size: finalBlob.size,
  };
}
