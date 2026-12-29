import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import type { Item, TurnItem } from "./types";

export type AdvisorCard = { title: string; lead?: string; sections: { title: string; lines: string[] }[]; ids: number[]; raw: string };
const strings = (v: unknown, nonempty = true): v is string[] =>
  Array.isArray(v) && (!nonempty || v.length > 0) && v.every(s => typeof s === "string" && (!nonempty || !!s.trim()));

/** Only a settled host reply marker on this exact completed turn authorizes display.
 * Do not recognize ordinary pasted JSON, a worker name/title or a streamed draft. */
export function advisorReplyProjection(turn: TurnItem | undefined, items: readonly Item[]): AdvisorCard | undefined {
  const m = turn?.advisorReply;
  if (turn?.stopReason !== "end_turn" || !m || !turn.turnInstanceId || m.turnInstanceId !== turn.turnInstanceId || !Array.isArray(m.itemIds) || !m.itemIds.length ||
      m.itemIds.length > 16_384 || !/^[\da-f]{64}$/.test(m.sourceSha256)) return;
  const target = new Set(m.itemIds);
  if (target.size !== m.itemIds.length) return;
  const parts: string[] = [];
  let chars = 0;
  for (const it of items) if (target.has(it.id)) {
    if (it.id !== m.itemIds[parts.length] || it.type !== "assistant" || it.deferred || it.printedTool) return;
    const p = it.text.trim(); chars += p.length + (parts.length ? 2 : 0);
    if (chars > 16 * 1024) return;
    parts.push(p);
  }
  if (parts.length !== target.size) return;
  const raw = parts.join("\n\n"), encoded = new TextEncoder().encode(raw);
  if (encoded.length > 16 * 1024 || bytesToHex(sha256(encoded)) !== m.sourceSha256) return;
  const fenced = /^\x60{3}json([\s\S]*)\x60{3}$/.exec(raw);
  let v; try { v=JSON.parse((fenced?.[1] ?? raw).trim()); } catch { return; }
  if (!v || typeof v !== "object" || Array.isArray(v)) return;
  if (m.role === "planner" && typeof v.plan === "string" && v.plan.trim() && strings(v.acceptance))
    return { title:"实施方案", lead:v.plan, sections:[{title:"验收标准",lines:v.acceptance}], ids:m.itemIds, raw };
  if (m.role !== "verifier" || !strings(v.evidence) || !strings(v.issues,false)) return;
  const verdict = v.verdict === "pass" && !v.issues.length ? "通过" : v.verdict === "fail" ? "未通过" : v.verdict === "unknown" ? "无法核实" : undefined;
  if (!verdict) return;
  return { title:"验证意见：" + verdict, sections:[{title:"依据",lines:v.evidence},
    ...(v.issues.length ? [{title:"待解决",lines:v.issues}] : [])], ids:m.itemIds, raw };
}
