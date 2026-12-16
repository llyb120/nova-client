import { createEffect, createRoot, createSignal, untrack } from "solid-js";
import {
  formatAgyPromptAfterImagePaste,
  formatTerminalPromptWithPaths,
  isAgySlashUiCommand,
  partitionAgyAttachmentPaths,
} from "./agyTerminalPrompt";
import { api } from "./ipc";
import { prepareTerminalPromptWithDelegateBrief, resetBriefSentRevision } from "./orchestrator";
import { state } from "./store";
import { getTerminalGroup, registerTerminalReclaimGuard, sendTerminalInput } from "./terminalSessions";
import type { PromptImage } from "./types";

export type TerminalQueuedPrompt = {
  id: string;
  threadId: string;
  text: string;
  ts: number;
  images: PromptImage[];
};

export type TerminalQueueDispatcher = (
  item: TerminalQueuedPrompt,
  steerNow: boolean,
) => Promise<boolean>;

const [terminalQueuedPrompts, setTerminalQueuedPrompts] = createSignal<TerminalQueuedPrompt[]>([]);
const [terminalQueueDispatchingIds, setTerminalQueueDispatchingIds] = createSignal<Set<string>>(new Set());
const [terminalQueueFailedIds, setTerminalQueueFailedIds] = createSignal<Set<string>>(new Set());
/** 用户主动停止后挂起自动投递，队列保留供手动发送、引导或撤回。 */
const [terminalQueueHeldThreadIds, setTerminalQueueHeldThreadIds] = createSignal<Set<string>>(new Set());
/** 前台视图刚乐观发送或正在运行中的线程集合，防止后端running未同步前连发下一条。 */
const [terminalQueueBusyThreads, setTerminalQueueBusyThreads] = createSignal<Set<string>>(new Set());
/** 刚向终端提交了一条提示词、正在等待后端 running 置位的线程集合（跨视图切换保留，并带超时自愈）。 */
const [terminalQueuePendingStartThreads, setTerminalQueuePendingStartThreads] = createSignal<Set<string>>(new Set());

export {
  terminalQueuedPrompts,
  terminalQueueDispatchingIds,
  terminalQueueFailedIds,
  terminalQueueHeldThreadIds,
  terminalQueuePendingStartThreads,
};

const viewDispatchers = new Map<string, TerminalQueueDispatcher>();
const inFlight = new Set<string>();
const pendingStartTimers = new Map<string, ReturnType<typeof setTimeout>>();
export const TERMINAL_QUEUE_PENDING_START_MS = 4000;

export function isTerminalPromptPendingStart(threadId: string | null | undefined): boolean {
  if (!threadId) return false;
  return terminalQueuePendingStartThreads().has(threadId);
}

export function clearTerminalPromptDispatched(threadId: string | null | undefined): void {
  if (!threadId) return;
  const timer = pendingStartTimers.get(threadId);
  if (timer !== undefined) {
    clearTimeout(timer);
    pendingStartTimers.delete(threadId);
  }
  setTerminalQueuePendingStartThreads((ids) => {
    if (!ids.has(threadId)) return ids;
    const next = new Set(ids);
    next.delete(threadId);
    return next;
  });
}

export function markTerminalPromptDispatched(
  threadId: string | null | undefined,
  timeoutMs = TERMINAL_QUEUE_PENDING_START_MS,
): void {
  if (!threadId) return;
  const prevTimer = pendingStartTimers.get(threadId);
  if (prevTimer !== undefined) clearTimeout(prevTimer);
  setTerminalQueuePendingStartThreads((ids) => {
    if (ids.has(threadId)) return ids;
    const next = new Set(ids);
    next.add(threadId);
    return next;
  });
  const timer = setTimeout(() => {
    pendingStartTimers.delete(threadId);
    setTerminalQueuePendingStartThreads((ids) => {
      if (!ids.has(threadId)) return ids;
      const next = new Set(ids);
      next.delete(threadId);
      return next;
    });
  }, Math.max(50, timeoutMs));
  pendingStartTimers.set(threadId, timer);
}

export function registerTerminalQueueDispatcher(
  threadId: string,
  dispatcher: TerminalQueueDispatcher,
): () => void {
  viewDispatchers.set(threadId, dispatcher);
  return () => {
    if (viewDispatchers.get(threadId) === dispatcher) {
      viewDispatchers.delete(threadId);
    }
  };
}

export function setTerminalQueueViewBusy(
  threadId: string | null | undefined,
  busy: boolean,
  options?: { preservePendingStart?: boolean },
): void {
  if (!threadId) return;
  let wasBusy = false;
  setTerminalQueueBusyThreads((ids) => {
    wasBusy = ids.has(threadId);
    if (wasBusy === busy) return ids;
    const next = new Set(ids);
    if (busy) next.add(threadId);
    else next.delete(threadId);
    return next;
  });
  if (!busy && wasBusy && !options?.preservePendingStart) {
    clearTerminalPromptDispatched(threadId);
  }
}

export function holdTerminalPromptQueue(threadId: string | null | undefined): void {
  if (!threadId) return;
  clearTerminalPromptDispatched(threadId);
  setTerminalQueueHeldThreadIds((ids) => {
    if (ids.has(threadId)) return ids;
    const next = new Set(ids);
    next.add(threadId);
    return next;
  });
}

export function releaseTerminalPromptQueue(threadId: string | null | undefined): void {
  if (!threadId) return;
  setTerminalQueueHeldThreadIds((ids) => {
    if (!ids.has(threadId)) return ids;
    const next = new Set(ids);
    next.delete(threadId);
    return next;
  });
}

export function enqueueTerminalPrompt(
  threadId: string,
  text: string,
  images: PromptImage[],
  id?: string,
): void {
  const now = Date.now();
  const itemId = id?.trim() || `${threadId}:term-queued:${now}:${Math.random().toString(36).slice(2, 8)}`;
  setTerminalQueuedPrompts((items) => {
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

export function removeTerminalQueuedPrompt(itemId: string): TerminalQueuedPrompt | null {
  let removed: TerminalQueuedPrompt | null = null;
  let releaseThreadId: string | null = null;
  setTerminalQueuedPrompts((items) => {
    const next = items.filter((queued) => {
      if (queued.id !== itemId) return true;
      removed = queued;
      return false;
    });
    if (removed) {
      const pending = next.some((queued) => queued.threadId === removed!.threadId);
      void api.setPromptQueuePending(removed.threadId, pending);
      if (!pending) releaseThreadId = removed.threadId;
    }
    return next;
  });
  if (releaseThreadId) releaseTerminalPromptQueue(releaseThreadId);
  setTerminalQueueFailedIds((ids) => {
    if (!ids.has(itemId)) return ids;
    const next = new Set(ids);
    next.delete(itemId);
    return next;
  });
  return removed;
}

export function clearTerminalPromptQueue(threadId: string): void {
  const removedIds: string[] = [];
  setTerminalQueuedPrompts((items) => {
    const next = items.filter((item) => {
      if (item.threadId !== threadId) return true;
      removedIds.push(item.id);
      return false;
    });
    return next;
  });
  if (removedIds.length > 0) {
    void api.setPromptQueuePending(threadId, false);
    setTerminalQueueFailedIds((ids) => {
      let changed = false;
      const next = new Set(ids);
      for (const id of removedIds) {
        if (next.delete(id)) changed = true;
      }
      return changed ? next : ids;
    });
  }
  clearTerminalPromptDispatched(threadId);
  releaseTerminalPromptQueue(threadId);
}

function sameImageSet(a: PromptImage[], b: PromptImage[]): boolean {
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

/** 撤下与即将手动发送内容重复的终端排队条目，避免空闲发送结束后再重复投递一次。 */
export function dropTerminalQueuedPromptsMatching(
  threadId: string,
  text: string,
  images: PromptImage[],
): void {
  const target = text.trim();
  if (!target && images.length === 0) return;
  for (const queued of untrack(terminalQueuedPrompts)) {
    if (queued.threadId !== threadId) continue;
    if (queued.text.trim() !== target) continue;
    if (!sameImageSet(queued.images, images)) continue;
    removeTerminalQueuedPrompt(queued.id);
  }
}

async function fallbackDispatchTerminalItem(
  item: TerminalQueuedPrompt,
  steerNow: boolean,
): Promise<boolean> {
  const tab = untrack(() => getTerminalGroup(`thread:${item.threadId}`).tabs()[0]);
  if (!tab || tab.disposed || tab.status() !== "running") return false;
  if (tab.cliKind && tab.cliReady && !untrack(tab.cliReady)) {
    return false;
  }
  const paths = item.images.length > 0
    ? await api.saveTerminalAttachments(item.images.map((img) => ({ ...img })))
    : [];
  if (paths.length !== item.images.length) {
    throw new Error("部分附件未能写入终端草稿");
  }
  const threadMeta = untrack(() => state.threads?.find((t) => t.id === item.threadId));
  const isDevin = tab.cliKind === "devin" || threadMeta?.terminalConfig?.mode === "devin";
  const isAgy =
    tab.cliKind === "antigravity" ||
    threadMeta?.terminalConfig?.mode === "antigravity" ||
    !!threadMeta?.terminalConfig?.agyAccountId ||
    !!threadMeta?.agyConversationId;
  const isCodex =
    tab.cliKind === "codex" ||
    threadMeta?.terminalConfig?.mode === "codex" ||
    !!threadMeta?.terminalConfig?.codexAccountId ||
    !!threadMeta?.codexSessionId;
  const supportsRichCli = (isAgy || isCodex) && !isDevin;
  const submitMode: boolean | "steer" =
    steerNow && untrack(() => !!state.running[item.threadId]) ? "steer" : true;
  const partitioned = supportsRichCli && paths.length > 0
    ? partitionAgyAttachmentPaths(paths)
    : null;
  if (partitioned && partitioned.nativeImagePaths.length > 0) {
    const cleanText = item.text.replace(/\r\n/g, "\n").trim();
    const briefRef: { current: Awaited<ReturnType<typeof prepareTerminalPromptWithDelegateBrief>> | null } = {
      current: null,
    };
    let pastedImageCount = 0;
    let ok = false;
    try {
      ok = await sendTerminalInput(tab, "", {
        submit: submitMode,
        useTerminalPaste: false,
        allowEditorFastPath: () => pastedImageCount === 0,
        beforeText: async () => {
          let pasted: string[] = [];
          let failed: string[] = partitioned.nativeImagePaths;
          if (api.pasteAgyTerminalImages) {
            try {
              const res = await api.pasteAgyTerminalImages(tab.id, partitioned.nativeImagePaths);
              pasted = res.pastedPaths ?? [];
              failed = res.fallbackPaths ?? [];
            } catch {
              pasted = [];
              failed = partitioned.nativeImagePaths;
            }
          }
          pastedImageCount = pasted.length;
          if (pasted.length > 0) {
            await new Promise<void>((resolve) => setTimeout(resolve, 120));
          }
          const resolvedText = formatAgyPromptAfterImagePaste(
            cleanText,
            pasted.length,
            [...failed, ...partitioned.fallbackPaths],
            true,
          );
          if (resolvedText) {
            briefRef.current = await prepareTerminalPromptWithDelegateBrief(item.threadId, resolvedText);
            return briefRef.current.payload;
          }
          return resolvedText;
        },
      });
    } catch (err) {
      briefRef.current?.rollback();
      throw err;
    }
    if (!ok) {
      briefRef.current?.rollback();
    } else {
      briefRef.current?.commit();
    }
    return ok;
  }
  const payload = formatTerminalPromptWithPaths(item.text, paths);
  if (!payload) return false;
  const isClearCmd = /^\/clear(?:\s|$)/i.test(payload.trim());
  let outboundPayload = payload;
  let preparedBrief: Awaited<ReturnType<typeof prepareTerminalPromptWithDelegateBrief>> | null = null;
  if (supportsRichCli && !isAgySlashUiCommand(payload)) {
    preparedBrief = await prepareTerminalPromptWithDelegateBrief(item.threadId, payload);
    outboundPayload = preparedBrief.payload;
  }
  let ok = false;
  try {
    ok = await sendTerminalInput(tab, outboundPayload, { submit: submitMode, useTerminalPaste: false });
  } catch (err) {
    preparedBrief?.rollback();
    throw err;
  }
  if (!ok) {
    preparedBrief?.rollback();
  } else {
    preparedBrief?.commit();
    if (supportsRichCli && isClearCmd) {
      resetBriefSentRevision(item.threadId);
    }
  }
  return ok;
}

export async function dispatchTerminalQueuedPrompt(
  item: TerminalQueuedPrompt,
  steerNow = false,
): Promise<boolean> {
  if (inFlight.has(item.id)) return false;
  inFlight.add(item.id);
  releaseTerminalPromptQueue(item.threadId);
  setTerminalQueueFailedIds((ids) => {
    if (!ids.has(item.id)) return ids;
    const next = new Set(ids);
    next.delete(item.id);
    return next;
  });
  setTerminalQueueDispatchingIds((ids) => new Set(ids).add(item.id));
  try {
    const hasMore = untrack(terminalQueuedPrompts).some(
      (queued) => queued.threadId === item.threadId && queued.id !== item.id,
    );
    void api.setPromptQueuePending(item.threadId, hasMore);
    const dispatcher = viewDispatchers.get(item.threadId);
    const wasRunning = untrack(() => !!state.running[item.threadId]);
    const ok = dispatcher
      ? await dispatcher(item, steerNow)
      : await fallbackDispatchTerminalItem(item, steerNow);
    if (!ok) {
      setTerminalQueueFailedIds((ids) => new Set(ids).add(item.id));
      void api.setPromptQueuePending(item.threadId, true);
      return false;
    }
    if (!steerNow || !wasRunning) {
      // 无论前台还是后台投递，发送后在后端 running 置位前先占位，防止后续队列条目被瞬间连续倾泻。
      markTerminalPromptDispatched(item.threadId);
    }
    setTerminalQueuedPrompts((items) => items.filter((queued) => queued.id !== item.id));
    return true;
  } catch (error) {
    console.error("发送终端排队提示词失败", error);
    setTerminalQueueFailedIds((ids) => new Set(ids).add(item.id));
    void api.setPromptQueuePending(item.threadId, true);
    return false;
  } finally {
    inFlight.delete(item.id);
    setTerminalQueueDispatchingIds((ids) => {
      const next = new Set(ids);
      next.delete(item.id);
      return next;
    });
  }
}

/** 任意终端 CLI 会话回合结束后按 FIFO 自动投递；支持后台运行中的终端标签。 */
function startTerminalPromptQueueDispatcher() {
  createRoot(() => {
    // 后端确认进入 running 后释放乐观等待占位，由真实 running 状态接管阻塞。
    createEffect(() => {
      const pending = terminalQueuePendingStartThreads();
      const started: string[] = [];
      for (const tid of pending) {
        if (state.running[tid]) started.push(tid);
      }
      return started;
    }, (started) => {
      if (started.length === 0) return;
      untrack(() => {
        for (const tid of started) clearTerminalPromptDispatched(tid);
      });
    });

    createEffect(() => {
      const items = terminalQueuedPrompts();
      const held = terminalQueueHeldThreadIds();
      const dispatching = terminalQueueDispatchingIds();
      const failed = terminalQueueFailedIds();
      const busyThreads = terminalQueueBusyThreads();
      const pendingStart = terminalQueuePendingStartThreads();
      const seenThreads = new Set<string>();
      const ready: TerminalQueuedPrompt[] = [];

      for (const item of items) {
        if (seenThreads.has(item.threadId)) continue;
        if (
          held.has(item.threadId) ||
          state.running[item.threadId] ||
          busyThreads.has(item.threadId) ||
          pendingStart.has(item.threadId)
        ) {
          seenThreads.add(item.threadId);
          continue;
        }
        if (dispatching.has(item.id)) {
          seenThreads.add(item.threadId);
          continue;
        }
        if (failed.has(item.id)) continue;
        const tab = getTerminalGroup(`thread:${item.threadId}`).tabs()[0];
        if (
          !tab ||
          tab.disposed ||
          tab.status() !== "running" ||
          (tab.cliKind && tab.cliReady && !tab.cliReady())
        ) {
          seenThreads.add(item.threadId);
          continue;
        }
        seenThreads.add(item.threadId);
        ready.push(item);
      }
      return ready;
    }, (ready) => {
      untrack(() => {
        for (const item of ready) void dispatchTerminalQueuedPrompt(item, false);
      });
    });
  });
}

startTerminalPromptQueueDispatcher();

registerTerminalReclaimGuard((threadId) => {
  if (state.running[threadId]) return true;
  if (untrack(terminalQueueBusyThreads).has(threadId)) return true;
  if (untrack(terminalQueuePendingStartThreads).has(threadId)) return true;
  if (untrack(terminalQueuedPrompts).some((item) => item.threadId === threadId)) return true;
  return false;
});
