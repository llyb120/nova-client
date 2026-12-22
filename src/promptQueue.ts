import { listen } from "@tauri-apps/api/event";
import { createEffect, createRoot, createSignal, untrack } from "solid-js";
import { api } from "./ipc";
import { loadPersistedPromptQueue, savePersistedPromptQueue } from "./promptQueueStorage";
import {
  isStarlinkQueueDispatchReady,
  isStarlinkTransientNotSentError,
  verifyStarlinkDispatchConnection,
} from "./starlink/bridge";
import { isWebStarlinkMode } from "./starlink/env";
import { sendPrompt, sendPromptTo, setPromptQueuedThreads, state } from "./store";
import type { PromptImage } from "./types";

export type QueuedPrompt = {
  id: string;
  threadId: string;
  text: string;
  ts: number;
  images: PromptImage[];
};

const PROMPT_QUEUE_STORAGE_KEY = "fd:promptQueue:v1";

function shouldPersistPromptQueue(): boolean {
  return isWebStarlinkMode();
}

function isDocumentHidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

const initialHydrated = shouldPersistPromptQueue()
  ? loadPersistedPromptQueue(PROMPT_QUEUE_STORAGE_KEY)
  : { items: [] as QueuedPrompt[], heldThreadIds: new Set<string>(), failedIds: new Set<string>() };

const [queuedPrompts, setQueuedPrompts] = createSignal<QueuedPrompt[]>(initialHydrated.items);
const [dispatchingQueueIds, setDispatchingQueueIds] = createSignal<Set<string>>(new Set());
const [failedQueueIds, setFailedQueueIds] = createSignal<Set<string>>(initialHydrated.failedIds);
/** 用户主动停止后挂起自动投递，队列保留供手动发送或撤回。 */
const [queueHeldThreadIds, setQueueHeldThreadIds] = createSignal<Set<string>>(initialHydrated.heldThreadIds);
/** 遇到发送前瞬态断线错误时的短暂退避锁，防止状态尚未同步到 reconnecting 时紧循环重试。 */
const [transientCooldownThreads, setTransientCooldownThreads] = createSignal<Set<string>>(new Set());
const transientCooldownTimers = new Map<string, ReturnType<typeof setTimeout>>();

function setTransientCooldown(threadId: string, ms = 400): void {
  const prev = transientCooldownTimers.get(threadId);
  if (prev !== undefined) clearTimeout(prev);
  setTransientCooldownThreads((ids) => {
    if (ids.has(threadId)) return ids;
    const next = new Set(ids);
    next.add(threadId);
    return next;
  });
  const timer = setTimeout(() => {
    transientCooldownTimers.delete(threadId);
    setTransientCooldownThreads((ids) => {
      if (!ids.has(threadId)) return ids;
      const next = new Set(ids);
      next.delete(threadId);
      return next;
    });
  }, ms);
  transientCooldownTimers.set(threadId, timer);
}

function clearTransientCooldown(threadId?: string): void {
  if (threadId) {
    const timer = transientCooldownTimers.get(threadId);
    if (timer !== undefined) {
      clearTimeout(timer);
      transientCooldownTimers.delete(threadId);
    }
    setTransientCooldownThreads((ids) => {
      if (!ids.has(threadId)) return ids;
      const next = new Set(ids);
      next.delete(threadId);
      return next;
    });
    return;
  }
  for (const timer of transientCooldownTimers.values()) clearTimeout(timer);
  transientCooldownTimers.clear();
  setTransientCooldownThreads((ids) => (ids.size === 0 ? ids : new Set<string>()));
}

export { queuedPrompts, dispatchingQueueIds, failedQueueIds, queueHeldThreadIds };

export function holdPromptQueue(threadId: string | null | undefined) {
  if (!threadId) return;
  setQueueHeldThreadIds((ids) => {
    if (ids.has(threadId)) return ids;
    const next = new Set(ids);
    next.add(threadId);
    return next;
  });
}

export function releasePromptQueue(threadId: string | null | undefined) {
  if (!threadId) return;
  setQueueHeldThreadIds((ids) => {
    if (!ids.has(threadId)) return ids;
    const next = new Set(ids);
    next.delete(threadId);
    return next;
  });
}

export function enqueuePrompt(
  threadId: string,
  text: string,
  images: PromptImage[],
  id?: string,
) {
  const now = Date.now();
  const itemId = id?.trim() || `${threadId}:queued:${now}:${Math.random().toString(36).slice(2, 8)}`;
  setQueuedPrompts((items) => {
    if (items.some((queued) => queued.id === itemId)) return items;
    return [
      ...items,
      {
        id: itemId,
        threadId,
        text,
        ts: now,
        images: images.map((image) => ({ ...image })),
      },
    ];
  });
  void api.setPromptQueuePending(threadId, true);
}

export function removeQueuedPrompt(itemId: string): QueuedPrompt | null {
  let removed: QueuedPrompt | null = null;
  let releaseThreadId: string | null = null;
  setQueuedPrompts((items) => {
    const next = items.filter((queued) => {
      if (queued.id !== itemId) return true;
      removed = queued;
      return false;
    });
    if (removed) {
      const pending = next.some((queued) => queued.threadId === removed!.threadId);
      void api.setPromptQueuePending(removed.threadId, pending);
      // 必须在 setQueuedPrompts 提交后再 release：更新器内改 hold 会触发
      // dispatcher，此时 queuedPrompts 仍是旧值，撤回会被误当成发送。
      // 在更新器内取出 threadId：TS6 在回调外会把闭包赋值的 removed 收窄成 never。
      if (!pending) releaseThreadId = removed.threadId;
    }
    return next;
  });
  if (releaseThreadId) releasePromptQueue(releaseThreadId);
  setFailedQueueIds((ids) => {
    if (!ids.has(itemId)) return ids;
    const next = new Set(ids);
    next.delete(itemId);
    return next;
  });
  return removed;
}

/** 附件集合比较：重发时的图片是克隆对象，按名称/类型/大小判定是否同一批。 */
function sameImageSet(a: PromptImage[], b: PromptImage[]) {
  if (a.length !== b.length) return false;
  return a.every((image, index) => {
    const other = b[index];
    return (
      image.name === other.name &&
      image.mimeType === other.mimeType &&
      image.size === other.size
    );
  });
}

/**
 * 撤下与即将手动发送内容重复的排队条目。
 * 用户停止后重新输入同一条提示词（例如从历史里取回刚排队的那条）时，队列里往往
 * 还留着停止前排入的同一份内容；放任它在手动那轮结束后自动投递，用户就会看到
 * 两条完全相同的消息。
 */
export function dropQueuedPromptsMatching(
  threadId: string,
  text: string,
  images: PromptImage[],
) {
  const target = text.trim();
  if (!target && images.length === 0) return;
  for (const queued of queuedPrompts()) {
    if (queued.threadId !== threadId) continue;
    if (queued.text.trim() !== target) continue;
    if (!sameImageSet(queued.images, images)) continue;
    removeQueuedPrompt(queued.id);
  }
}

const inFlight = new Set<string>();
const transmittingIds = new Set<string>();

function persistPromptQueueNow(): void {
  if (!shouldPersistPromptQueue()) return;
  savePersistedPromptQueue(PROMPT_QUEUE_STORAGE_KEY, {
    items: untrack(queuedPrompts),
    heldThreadIds: [...untrack(queueHeldThreadIds)],
    failedIds: [...untrack(failedQueueIds)],
    inFlightIds: [...transmittingIds],
  });
}

function threadSupportsSteer(threadId: string): boolean {
  const kind = untrack(() =>
    state.currentId === threadId
      ? state.agentKind
      : state.threads?.find((thread) => thread.id === threadId)?.agentKind,
  );
  return kind === undefined || kind === "lyra";
}

export async function dispatchQueuedPrompt(
  item: QueuedPrompt,
  steerNow = false,
  options?: { auto?: boolean },
) {
  if (inFlight.has(item.id)) return;
  const isAuto = options?.auto === true;
  if (isAuto && !untrack(isStarlinkQueueDispatchReady)) return;
  if (steerNow && untrack(() => state.running[item.threadId]) && !threadSupportsSteer(item.threadId)) {
    return;
  }
  // 同步锁不依赖下一次响应式 flush，防止同一帧内重复投递。
  inFlight.add(item.id);
  let promptSendStarted = false;
  try {
    if (isAuto && isWebStarlinkMode() && isDocumentHidden()) {
      const alive = await verifyStarlinkDispatchConnection();
      if (!alive || !untrack(isStarlinkQueueDispatchReady)) return;
      const stillQueued = untrack(queuedPrompts).some((queued) => queued.id === item.id);
      if (
        !stillQueued ||
        untrack(queueHeldThreadIds).has(item.threadId) ||
        untrack(() => !!state.running[item.threadId])
      ) {
        return;
      }
    }
    // 用户主动发送或恢复队列后，允许后续条目在回合结束后继续自动投递。
    releasePromptQueue(item.threadId);
    setFailedQueueIds((ids) => {
      if (!ids.has(item.id)) return ids;
      const next = new Set(ids);
      next.delete(item.id);
      return next;
    });
    setDispatchingQueueIds((ids) => new Set(ids).add(item.id));
    const hasMore = untrack(() => queuedPrompts()).some(
      (queued) => queued.threadId === item.threadId && queued.id !== item.id,
    );
    // 必须先更新后端标记再发下一轮，避免最后一轮仍被当作队列中间轮次。
    await api.setPromptQueuePending(item.threadId, hasMore);
    promptSendStarted = true;
    transmittingIds.add(item.id);
    persistPromptQueueNow();
    if (steerNow && untrack(() => state.currentId) === item.threadId) {
      await sendPrompt(item.text, item.images);
    } else {
      await sendPromptTo(item.threadId, item.text, item.images);
    }
    setQueuedPrompts((items) => items.filter((queued) => queued.id !== item.id));
  } catch (error) {
    console.error("发送排队提示词失败", error);
    const notSent =
      isStarlinkTransientNotSentError(error) ||
      (!promptSendStarted && !untrack(isStarlinkQueueDispatchReady));
    if (notSent) {
      setTransientCooldown(item.threadId);
    } else {
      setFailedQueueIds((ids) => new Set(ids).add(item.id));
    }
  } finally {
    inFlight.delete(item.id);
    if (transmittingIds.delete(item.id)) {
      persistPromptQueueNow();
    }
    setDispatchingQueueIds((ids) => {
      if (!ids.has(item.id)) return ids;
      const next = new Set(ids);
      next.delete(item.id);
      return next;
    });
  }
}

/** 任意会话回合结束后按 FIFO 自动投递；不依赖 Composer 是否挂载或是否为前台会话。 */
function startPromptQueueDispatcher() {
  createRoot(() => {
    // Web Starlink 持久化排队项，避免手机后台杀页/重载后丢失尚未发送的队列消息。
    createEffect(() => {
      const items = queuedPrompts();
      const held = queueHeldThreadIds();
      const failed = failedQueueIds();
      return { items, held, failed };
    }, ({ items, held, failed }) => {
      if (!shouldPersistPromptQueue()) return;
      savePersistedPromptQueue(PROMPT_QUEUE_STORAGE_KEY, {
        items,
        heldThreadIds: [...held],
        failedIds: [...failed],
        inFlightIds: [...transmittingIds],
      });
    });

    // 队列占位镜像进 store：回合结束到下一条自动投递之间的空档，任务链仍算未结束。
    // 挂起的队列与队首已失败阻塞的队列不占位（不会继续自动投递）。
    createEffect(() => {
      const held = queueHeldThreadIds();
      const failed = failedQueueIds();
      const blockedThreads = new Set<string>();
      const ids = new Set<string>();
      for (const item of queuedPrompts()) {
        if (held.has(item.threadId) || blockedThreads.has(item.threadId)) continue;
        if (failed.has(item.id)) {
          blockedThreads.add(item.threadId);
          continue;
        }
        ids.add(item.threadId);
      }
      return ids;
    }, ids => untrack(() => setPromptQueuedThreads(ids)));
    createEffect(() => isStarlinkQueueDispatchReady(), (ready, prevReady) => {
      if (ready && prevReady === false) {
        untrack(() => clearTransientCooldown());
      }
    });
    createEffect(() => {
      if (!isStarlinkQueueDispatchReady()) return [];
      const items = queuedPrompts();
      const held = queueHeldThreadIds();
      const dispatching = dispatchingQueueIds();
      const failed = failedQueueIds();
      const cooling = transientCooldownThreads();
      const seenThreads = new Set<string>();
      const ready: QueuedPrompt[] = [];

      for (const item of items) {
        if (seenThreads.has(item.threadId)) continue;
        // 挂起/运行中/瞬态退避中：本会话后面的条目都先别动。
        if (held.has(item.threadId) || state.running[item.threadId] || cooling.has(item.threadId)) {
          seenThreads.add(item.threadId);
          continue;
        }
        // 发送中的队首必须占住整个会话；否则 dispatching 状态触发 effect 重跑时，
        // 会在 running 尚未置位前把同一会话的下一条也并发发出。
        if (dispatching.has(item.id)) {
          seenThreads.add(item.threadId);
          continue;
        }
        // 队首失败时阻塞同会话后续条目，严格保序，避免跳过失败项乱序发送。
        if (failed.has(item.id)) {
          seenThreads.add(item.threadId);
          continue;
        }
        seenThreads.add(item.threadId);
        ready.push(item);
      }
      return ready;
    }, ready => {
      untrack(() => {
        for (const item of ready) void dispatchQueuedPrompt(item, false, { auto: true });
      });
    });
  });
}

/** 远程控制忙碌时入队：与桌面 Composer 共用同一条提示词队列和操作界面。 */
function startRemotePromptQueueBridge() {
  if (
    typeof window === "undefined" ||
    typeof (window as { __TAURI_INTERNALS__?: { invoke?: unknown } }).__TAURI_INTERNALS__?.invoke !== "function"
  ) {
    return;
  }
  void listen<{ threadId: string; text: string; images?: PromptImage[]; id?: string }>(
    "prompt-queue:enqueue",
    (event) => {
      const threadId = event.payload?.threadId;
      if (!threadId) return;
      enqueuePrompt(
        threadId,
        event.payload.text || "",
        event.payload.images || [],
        event.payload.id,
      );
    },
  );
  void listen<{ threadId?: string; id: string }>("prompt-queue:remove", (event) => {
    const id = event.payload?.id;
    if (!id) return;
    removeQueuedPrompt(id);
  });
  void listen<{ threadId?: string; id: string; steerNow?: boolean }>(
    "prompt-queue:send-now",
    (event) => {
      const id = event.payload?.id;
      if (!id) return;
      const item = queuedPrompts().find((queued) => queued.id === id);
      if (!item) return;
      void dispatchQueuedPrompt(item, !!event.payload?.steerNow);
    },
  );
}

startPromptQueueDispatcher();
startRemotePromptQueueBridge();
