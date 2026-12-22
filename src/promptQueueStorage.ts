import type { PromptImage } from "./types";

export type PersistedQueueItem = {
  id: string;
  threadId: string;
  text: string;
  ts: number;
  images: PromptImage[];
};

export type PersistedQueueState = {
  items: PersistedQueueItem[];
  heldThreadIds: string[];
  failedIds: string[];
  /** 页面崩溃/后台重载时仍在途发送的条目 ID；恢复时转入 failedIds，避免既不丢消息也不盲目重复发送。 */
  inFlightIds: string[];
};

type PersistedQueueEnvelope = PersistedQueueState & {
  version: 1;
  savedAt: number;
};

type StorageLike = Pick<Storage, "getItem" | "setItem" | "removeItem">;

const QUEUE_PERSIST_TTL_MS = 24 * 60 * 60 * 1000;
const FALLBACK_MAX_IMAGE_DATA_LEN = 256 * 1024;

function defaultStorage(): StorageLike | null {
  try {
    if (typeof window === "undefined" || !window.localStorage) return null;
    return window.localStorage;
  } catch {
    return null;
  }
}

function sanitizeImage(raw: unknown): PromptImage | null {
  if (!raw || typeof raw !== "object") return null;
  const rec = raw as Record<string, unknown>;
  const mimeType = typeof rec.mimeType === "string" ? rec.mimeType : "";
  const data = typeof rec.data === "string" ? rec.data : "";
  const name = typeof rec.name === "string" ? rec.name : "";
  if (!mimeType && !data && !name) return null;
  const out: PromptImage = { name, mimeType, data };
  if (typeof rec.size === "number" && Number.isFinite(rec.size)) out.size = rec.size;
  if (typeof rec.uri === "string") out.uri = rec.uri;
  return out;
}

function sanitizeItem(raw: unknown, now: number): PersistedQueueItem | null {
  if (!raw || typeof raw !== "object") return null;
  const rec = raw as Record<string, unknown>;
  const id = typeof rec.id === "string" ? rec.id.trim() : "";
  const threadId = typeof rec.threadId === "string" ? rec.threadId.trim() : "";
  if (!id || !threadId) return null;
  const text = typeof rec.text === "string" ? rec.text : "";
  const ts = typeof rec.ts === "number" && Number.isFinite(rec.ts) ? rec.ts : now;
  if (now - ts > QUEUE_PERSIST_TTL_MS) return null;
  const images = Array.isArray(rec.images)
    ? rec.images.map(sanitizeImage).filter((img): img is PromptImage => img !== null)
    : [];
  if (!text.trim() && images.length === 0) return null;
  return { id, threadId, text, ts, images };
}

export function loadPersistedPromptQueue(
  storageKey: string,
  storage: StorageLike | null = defaultStorage(),
  now = Date.now(),
): {
  items: PersistedQueueItem[];
  heldThreadIds: Set<string>;
  failedIds: Set<string>;
} {
  const empty = {
    items: [] as PersistedQueueItem[],
    heldThreadIds: new Set<string>(),
    failedIds: new Set<string>(),
  };
  if (!storage) return empty;
  let raw: string | null = null;
  try {
    raw = storage.getItem(storageKey);
  } catch {
    return empty;
  }
  if (!raw) return empty;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return empty;
  }
  if (!parsed || typeof parsed !== "object") return empty;
  const env = parsed as Partial<PersistedQueueEnvelope>;
  if (env.version !== 1) return empty;
  if (typeof env.savedAt === "number" && now - env.savedAt > QUEUE_PERSIST_TTL_MS) {
    try {
      storage.removeItem(storageKey);
    } catch {
      // ignore
    }
    return empty;
  }
  const seenIds = new Set<string>();
  const items: PersistedQueueItem[] = [];
  if (Array.isArray(env.items)) {
    for (const entry of env.items) {
      const clean = sanitizeItem(entry, now);
      if (!clean || seenIds.has(clean.id)) continue;
      seenIds.add(clean.id);
      items.push(clean);
    }
  }
  const threadIdsWithItems = new Set(items.map((item) => item.threadId));
  const heldThreadIds = new Set<string>();
  if (Array.isArray(env.heldThreadIds)) {
    for (const tid of env.heldThreadIds) {
      if (typeof tid === "string" && threadIdsWithItems.has(tid)) heldThreadIds.add(tid);
    }
  }
  const failedIds = new Set<string>();
  if (Array.isArray(env.failedIds)) {
    for (const id of env.failedIds) {
      if (typeof id === "string" && seenIds.has(id)) failedIds.add(id);
    }
  }
  // 页面在途发送被杀/重载：保留条目并标记为失败阻塞，待用户确认目标机状态后重发或撤回。
  if (Array.isArray(env.inFlightIds)) {
    for (const id of env.inFlightIds) {
      if (typeof id === "string" && seenIds.has(id)) failedIds.add(id);
    }
  }
  return { items, heldThreadIds, failedIds };
}

export function savePersistedPromptQueue(
  storageKey: string,
  state: PersistedQueueState,
  storage: StorageLike | null = defaultStorage(),
  now = Date.now(),
): void {
  if (!storage) return;
  if (state.items.length === 0) {
    try {
      storage.removeItem(storageKey);
    } catch {
      // ignore
    }
    return;
  }
  const itemIds = new Set(state.items.map((item) => item.id));
  const threadIds = new Set(state.items.map((item) => item.threadId));
  const envelope: PersistedQueueEnvelope = {
    version: 1,
    savedAt: now,
    items: state.items,
    heldThreadIds: state.heldThreadIds.filter((tid) => threadIds.has(tid)),
    failedIds: state.failedIds.filter((id) => itemIds.has(id)),
    inFlightIds: state.inFlightIds.filter((id) => itemIds.has(id)),
  };
  try {
    storage.setItem(storageKey, JSON.stringify(envelope));
    return;
  } catch {
    // 附件 base64 过大触发配额限制时，降级裁掉超大图片体但尽量保住排队文本与结构。
  }
  try {
    const compact: PersistedQueueEnvelope = {
      ...envelope,
      items: envelope.items.map((item) => ({
        ...item,
        images: item.images.filter((img) => (img.data?.length ?? 0) <= FALLBACK_MAX_IMAGE_DATA_LEN),
      })),
    };
    storage.setItem(storageKey, JSON.stringify(compact));
  } catch {
    // 存储不可用或空间耗尽时静默退回纯内存，绝不打断入队/发送流程。
  }
}
