import type { HistoryCursor, Item, ThreadHistoryPage } from "./types";

export interface DisplayHistory {
  owner: string;
  revision: string;
  before: HistoryCursor | null;
  after: HistoryCursor | null;
}

export function displayHistory(page: Omit<ThreadHistoryPage, "items"> & { id: string }): DisplayHistory | null {
  const revision = page.historyRevision ?? page.historyBefore?.revision ?? page.historyAfter?.revision;
  return revision == null ? null : {
    owner: page.id, revision, before: page.historyBefore ?? null, after: page.historyAfter ?? null,
  };
}

/** Keep an indexed window at the same revision; never bridge a gap on tail refresh. */
export function mergeHistoryTail(previous: readonly Item[], prior: DisplayHistory | null | undefined, incoming: Item[], next: DisplayHistory | null) {
  if (!prior || !next || prior.owner !== next.owner || prior.revision !== next.revision) return { items: incoming, history: next };
  if (prior.after) return { items: [...previous], history: prior };
  if (!next.before || !incoming.length) return { items: incoming, history: next };
  const at = previous.findIndex(item => item.id === incoming[0].id);
  if (at < 0 || incoming.slice(0, Math.min(incoming.length, previous.length - at)).some((item, i) => item.id !== previous[at + i].id)) {
    return { items: incoming, history: next };
  }
  return { items: [...previous.slice(0, at), ...incoming], history: { ...next, before: prior.before } };
}

export function mergeHistoryPage(items: readonly Item[], range: DisplayHistory, direction: "before" | "after", page: ThreadHistoryPage) {
  const cursor = range[direction];
  const next = direction === "before" ? page.historyBefore ?? null : page.historyAfter ?? null;
  if (!cursor || !page.items.length || page.items.length > 96
    || page.historyRevision != null && page.historyRevision !== cursor.revision
    || next && (next.revision !== cursor.revision || !Number.isSafeInteger(next.before) || next.before < 0
      || (direction === "before" ? next.before >= cursor.before : next.before <= cursor.before))) {
    throw Error("历史已更新，请重试");
  }
  const seen = new Set(items.map(item => item.id));
  const outside = page.items.filter(item => {
    if (seen.has(item.id)) return false;
    seen.add(item.id);
    return true;
  });
  return { items: direction === "before" ? [...outside, ...items] : [...items, ...outside],
    history: { ...range, [direction]: next } };
}
