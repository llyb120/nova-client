import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import type { Item } from "./types";

/**
 * Project only a host-attested exact original assistant suffix. Never discover
 * tool operations in ordinary text. Old/partial/mismatched snapshots remain
 * wholly visible. The source Item and original text stay unchanged.
 */
export function printedToolProjection(item: Item): { prefix: string; raw: string; recoveryRequested: boolean } | undefined {
  if (item.type !== "assistant" || item.deferred || !item.printedTool) return;
  const meta = item.printedTool;
  const text = item.text;
  const start = meta.suffixStartUtf16;
  if (meta.version !== 1 || typeof meta.recoveryRequested !== "boolean"
    || !Number.isSafeInteger(start) || start < 1 || start >= text.length
    || meta.sourceUtf16Len !== text.length || text[start - 1] !== "\n"
    || typeof meta.sourceSha256 !== "string" || !/^[0-9a-f]{64}$/.test(meta.sourceSha256)) return;
  const raw = text.slice(start);
  const record = raw.trimEnd();
  if (!record.startsWith("[Called tool ") || !record.endsWith("]") || /[\r\n]/.test(record)) return;
  if (bytesToHex(sha256(new TextEncoder().encode(text))) !== meta.sourceSha256) return;
  return { prefix: text.slice(0, start), raw, recoveryRequested: meta.recoveryRequested };
}
