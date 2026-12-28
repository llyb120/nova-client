import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import type { Item } from "./types";

/**
 * Project only a host-attested exact original assistant suffix. Never discover
 * tool operations in ordinary text. Old/partial/mismatched snapshots remain
 * wholly visible. The source Item and original text stay unchanged.
 */
export function printedToolProjection(item: Item): { prefix: string; raw: string; recoveryRequested: boolean; recordCount?: number; thinking?: boolean } | undefined {
  if (item.type !== "assistant" || item.deferred || !item.printedTool) return;
  const meta = item.printedTool;
  const text = item.text;
  const start = meta.suffixStartUtf16;
  if (typeof meta.recoveryRequested !== "boolean" || meta.sourceUtf16Len !== text.length
    || typeof meta.sourceSha256 !== "string" || !/^[0-9a-f]{64}$/.test(meta.sourceSha256)) return;
  if (meta.version === 2) {
    const end = meta.endUtf16;
    const count = meta.recordCount;
    if (start !== 0 || typeof end !== "number" || !Number.isSafeInteger(end) || end <= 0 || end > text.length
      || typeof count !== "number" || !Number.isSafeInteger(count) || count < 0 || count > 16
      || typeof meta.thinking !== "boolean" || (!meta.thinking && count < 2)
      || end > 64 * 1024 || (end < text.length && /[\uD800-\uDBFF]/.test(text[end - 1]))
      || (meta.recoveryRequested && end !== text.length)) return;
    const raw = text.slice(0, end);
    const encoder=new TextEncoder();
    if (encoder.encode(raw).length>64*1024 || bytesToHex(sha256(encoder.encode(text)))!==meta.sourceSha256) return;
    if (meta.thinking ? !raw.startsWith("<thinking>") || !raw.includes("</thinking>") : !raw.startsWith("[Called tool ")) return;
    if (count > 0 && (end !== text.length || !raw.trimEnd().endsWith("]"))) return;
    return { prefix: text.slice(end), raw, recoveryRequested: meta.recoveryRequested, recordCount:count, thinking:meta.thinking };
  }
  if (meta.version !== 1 || !Number.isSafeInteger(start) || start < 1 || start >= text.length
    || text[start - 1] !== "\n") return;
  const raw = text.slice(start);
  const record = raw.trimEnd();
  if (!record.startsWith("[Called tool ") || !record.endsWith("]") || /[\r\n]/.test(record)) return;
  if (bytesToHex(sha256(new TextEncoder().encode(text))) !== meta.sourceSha256) return;
  return { prefix: text.slice(0, start), raw, recoveryRequested: meta.recoveryRequested };
}


// Match the actual PrintedToolPresentation::verified_suffix guard: the
// entire record, including the sentinel and outer bracket, must fit in 8 KiB
// of UTF-8. This is stricter than the separate recovery payload limit.
const PRINTED_RECORD_MAX_BYTES = 8192;
const PRINTED_SENTINEL = "[Called tool ";
type PrintedLineShape = "partial" | "complete";

/**
 * Determine only whether a bounded tail is still a possible printed record.
 * Quotes/escapes and nested containers can contain literal closing braces.
 * Once the root JSON object closes, ordinary trailing text (before or after
 * the outer bracket) cannot be a valid host marker and must not be held.
 */
function printedObjectShape(args: string): PrintedLineShape | undefined {
  if (!args || !args.startsWith("{")) return args ? undefined : "partial";
  const stack: string[] = [];
  let quoted = false;
  let escaped = false;
  for (let i = 0; i < args.length; i++) {
    const c = args[i];
    if (quoted) {
      if (escaped) escaped = false;
      else if (c === "\\") escaped = true;
      else if (c === '"') quoted = false;
      else if (c.charCodeAt(0) < 32) return;
      continue;
    }
    if (c === '"') quoted = true;
    else if (c === "{" || c === "[") stack.push(c);
    else if (c === "}" || c === "]") {
      if (stack.pop() !== (c === "}" ? "{" : "[")) return;
      if (!stack.length) {
        // Only check syntax of a complete, byte-bounded object. No parsed
        // value is retained, trusted, or passed to any execution pathway.
        try { JSON.parse(args.slice(0, i + 1)); } catch { return; }
        const suffix = args.slice(i + 1).replace(/^[ \t]*/, "");
        return suffix === "]" ? "complete" : !suffix ? "partial" : undefined;
      }
    }
  }
  return "partial";
}

function printedLineShape(tail: string, anyToolName = false): PrintedLineShape | undefined {
  if (PRINTED_SENTINEL.startsWith(tail)) return "partial";
  if (!tail.startsWith(PRINTED_SENTINEL)) return;
  const remainder = tail.slice(PRINTED_SENTINEL.length);
  // Reasoning can print any provider tool identifier. Assistant recovery
  // remains limited to its original native read/bash declaration shape.
  const nameMatch = anyToolName ? /^[A-Za-z_][A-Za-z0-9_.:-]{0,127}(?= |$)/.exec(remainder) : undefined;
  const names = anyToolName ? (nameMatch ? [nameMatch[0]] : []) : ["read", "bash"];
  for (const name of names) {
    if (name.startsWith(remainder)) return "partial";
    if (!remainder.startsWith(name + " ")) continue;
    let args = remainder.slice(name.length + 1).trimStart();
    if ("with ".startsWith(args)) return "partial";
    if (args.startsWith("with ")) args = args.slice(5).trimStart();
    return printedObjectShape(args);
  }
}

/**
 * Display-only lookahead for the *currently streaming* assistant. The bridge
 * emits cumulative raw text before it can decide whether the reply really
 * ended in a printed tool record. Keep that possible final line out of the
 * live Markdown until the authoritative annotation or response boundary.
 * This is not an event, a verification, or tool authorization.
 *
 * Start at a partial sentinel (even a lone "["), so split provider chunks
 * cannot briefly reveal the command. Ordinary inline prose, quoted/fenced
 * text, non-native names, and new nonblank text after a record are not held.
 * Callers must release at the actual answer/tool/turn boundary; saved items,
 * provider history, copy/export, and all original text are unchanged.
 */
export function streamingPrintedToolPrefix(item: Item): string | undefined {
  if (item.type !== "assistant" || item.deferred || item.printedTool) return;
  const text = item.text;
  const trimmed = text.trimEnd();
  const start = trimmed.lastIndexOf("\n") + 1;
  if (!start) return; // no preceding work sentence
  // UTF-16 code units are a cheap lower bound for UTF-8 bytes. Short
  // circuit oversized lines before slicing, encoding, or checking JSON.
  if (trimmed.length - start > PRINTED_RECORD_MAX_BYTES) return;
  const tail = trimmed.slice(start);
  if (!tail || !(PRINTED_SENTINEL.startsWith(tail) || tail.startsWith(PRINTED_SENTINEL))
    || /[\r\n]/.test(tail)) return;
  const encoder = new TextEncoder();
  const bytes = encoder.encode(tail).byteLength;
  if (bytes > PRINTED_RECORD_MAX_BYTES) return;
  const shape = printedLineShape(tail);
  if (!shape) return;
  if (shape === "partial") {
    // An unfinished record needs at least the outer ']'. Real line breaks
    // cannot be part of the marker, and spaces on an unfinished line count
    // toward its byte cap until the closing bracket actually arrives.
    if (bytes >= PRINTED_RECORD_MAX_BYTES || text.indexOf("\n", start) !== -1
      || text.length - start >= PRINTED_RECORD_MAX_BYTES
      || text.length - start !== tail.length
        && encoder.encode(text.slice(start)).byteLength >= PRINTED_RECORD_MAX_BYTES) return;
  }
  const prefix = text.slice(0, start);
  const before = prefix.trimEnd();
  const lead = before.slice(before.lastIndexOf("\n") + 1);
  // A real host marker requires a short, standalone prospective lead. Don't
  // delay the common code/quote/example cases even when streamed.
  if (!/[:：]$/.test(lead) || lead.length > 480 || /^\s/.test(lead)
    || /(?:^|\n)[ \t]*(?:```|~~~|>|<pre|<code|<blockquote|<!--)/i.test(prefix)
    || /示例|样例|举例|演示|引用原文|日志原文|以下是原文|下面是原文|逐字|原样|example|verbatim|quote|literal/i.test(prefix)) return;
  return prefix;
}


/**
 * Presentation only for reasoning, including pre-existing completed Thought
 * rows. A syntactically standalone printed tool line is just model text:
 * never a tool event, receipt, authority or evidence. Actual ToolItem rows
 * are independent and untouched. Group the exact raw lines in one optional
 * disclosure, retaining the other thought text and all original item data.
 */
export function thoughtPrintedProjection(item: Item, live = false): {
  visible: string; raw: string; count: number; pending: boolean;
} | undefined {
  if (item.type !== "thought" || item.deferred) return;
  const text = item.text;
  // Common ordinary thought path: do not split or allocate line arrays.
  const last = text.lastIndexOf("\n") + 1;
  const partialSentinel = live && text.length > last && text.length - last <= PRINTED_SENTINEL.length
    && PRINTED_SENTINEL.startsWith(text.slice(last).trimEnd());
  if (!partialSentinel && !text.startsWith(PRINTED_SENTINEL) && !text.includes("\n" + PRINTED_SENTINEL)) return;

  const visible: string[] = [], records: string[] = [];
  let keepFrom = 0, pending = false;
  let fence: string | undefined, htmlClose: string | undefined, literalLead = false;
  const encoder = new TextEncoder();
  for (let start = 0; start < text.length;) {
    const nl = text.indexOf("\n", start);
    const end = nl < 0 ? text.length : nl;
    const next = nl < 0 ? end : end + 1;
    const line = text.slice(start, end);
    const trimmed = line.trimEnd();
    const fenceLine = /^[ \t]{0,3}(```+|~~~+)/.exec(trimmed);
    if (fence) {
      if (fenceLine && fenceLine[1][0] === fence[0] && fenceLine[1].length >= fence.length
        && !trimmed.slice(fenceLine[0].length).trim()) fence = undefined;
    } else if (htmlClose) {
      if (trimmed.toLowerCase().includes(htmlClose)) htmlClose = undefined;
    } else if (fenceLine) {
      fence = fenceLine[1];
    } else {
      const html = /^[ \t]*(?:<(pre|code|blockquote)(?:\s|>)|<!--)/i.exec(trimmed);
      if (html) {
        const close = html[1] ? "</" + html[1].toLowerCase() + ">" : "-->";
        if (!trimmed.toLowerCase().includes(close)) htmlClose = close;
      } else {
        const candidate = !!trimmed && (trimmed.startsWith(PRINTED_SENTINEL)
          || live && nl < 0 && PRINTED_SENTINEL.startsWith(trimmed));
        if (candidate) {
          // An explicit example/quote lead protects a whole consecutive
          // block; physical code/quote lines above are never candidates.
          if (!literalLead && trimmed.length <= PRINTED_RECORD_MAX_BYTES && !/[\r\n]/.test(trimmed)
            && encoder.encode(trimmed).byteLength <= PRINTED_RECORD_MAX_BYTES) {
            const shape = printedLineShape(trimmed, true);
            const hold = shape === "partial" && live && nl < 0
              && line.length < PRINTED_RECORD_MAX_BYTES && encoder.encode(line).byteLength < PRINTED_RECORD_MAX_BYTES;
            if (shape === "complete" || hold) {
              visible.push(text.slice(keepFrom, start)); keepFrom = next;
              if (hold) pending = true;
              else records.push(text.slice(start, next));
            }
          }
        } else if (trimmed.trim()) {
          // Do not turn explicit examples, quoted logs or blockquote
          // continuations into folded protocol records. A subsequent
          // ordinary sentence resets this local cue.
          literalLead = /^[ \t]*>/.test(trimmed)
            // These standalone labels explicitly introduce literal text,
            // not ordinary prospective reasoning about reference material.
            || /^[ \t]*(?:原文|参考原文|例如|比如|reference text|for instance)\s*[:：]$/i.test(trimmed)
            || /示例|样例|举例|演示|引用|日志原文|以下是原文|下面是原文|逐字|原样|\b(?:example|sample|quote|quoted|verbatim|literal)\b/i.test(trimmed);
        }
      }
    }
    start = next;
  }
  if (!records.length && !pending) return;
  visible.push(text.slice(keepFrom));
  return { visible: visible.join(""), raw: records.join(""), count: records.length, pending };
}
