import { createEffect, createRoot, createSignal, untrack } from "solid-js";
import {
  formatAgyPromptAfterImagePaste,
  formatTerminalPromptWithPaths,
  isAgySlashUiCommand,
  partitionAgyAttachmentPaths,
} from "./agyTerminalPrompt";
import { api } from "./ipc";
import { prepareTerminalPromptWithDelegateBrief, resetBriefSentRevision } from "./orchestrator";
import {
  cancelAutoSendTerminalDraft,
  hasAutoSendTerminalDraft,
  listAutoSendTerminalDraftThreadIds,
  onSessionDraftChange,
  peekSessionDraft,
  saveSessionDraft,
  takeSessionDraft,
  terminalDraftKey,
} from "./promptDraft";
import { state } from "./store";
import { getTerminalGroup, registerTerminalReclaimGuard, sendTerminalInput, type TerminalTab } from "./terminalSessions";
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
/** 前台已挂载 TerminalSessionView 的线程集合（用于区分前台接管与后台首条草稿自动发送）。 */
const [mountedTerminalViewThreads, setMountedTerminalViewThreads] = createSignal<Set<string>>(new Set());
/** 正在后台自动投递首条初始草稿的线程集合（防止重复投递与提前回收）。 */
const [terminalAutoSendingThreads, setTerminalAutoSendingThreads] = createSignal<Set<string>>(new Set());
/** 监听 sessionDrafts 变化，驱动未挂载 CLI 会话就绪后的首条草稿后台自动发送。 */
const [terminalAutoDraftVersion, setTerminalAutoDraftVersion] = createSignal(0);

export {
  terminalQueuedPrompts,
  terminalQueueDispatchingIds,
  terminalQueueFailedIds,
  terminalQueueHeldThreadIds,
  terminalQueuePendingStartThreads,
};

const viewDispatchers = new Map<string, TerminalQueueDispatcher>();
const inFlight = new Set<string>();
const autoSendInFlight = new Set<string>();
const pendingStartTimers = new Map<string, ReturnType<typeof setTimeout>>();
export const TERMINAL_QUEUE_PENDING_START_MS = 4000;

onSessionDraftChange(() => {
  setTerminalAutoDraftVersion((v) => v + 1);
});

export function isTerminalPromptPendingStart(threadId: string | null | undefined): boolean {
  if (!threadId) return false;
  return terminalQueuePendingStartThreads().has(threadId) || terminalAutoSendingThreads().has(threadId);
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
  setMountedTerminalViewThreads((ids) => {
    if (ids.has(threadId)) return ids;
    const next = new Set(ids);
    next.add(threadId);
    return next;
  });
  return () => {
    if (viewDispatchers.get(threadId) === dispatcher) {
      viewDispatchers.delete(threadId);
      setMountedTerminalViewThreads((ids) => {
        if (!ids.has(threadId)) return ids;
        const next = new Set(ids);
        next.delete(threadId);
        return next;
      });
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
  cancelAutoSendTerminalDraft(threadId);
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

async function sendTerminalPayload(
  threadId: string,
  tab: TerminalTab,
  text: string,
  images: PromptImage[],
  steerNow: boolean,
  options?: { fromHomeAutoSend?: boolean },
): Promise<"sent" | "failed" | "rejected"> {
  const paths = images.length > 0
    ? await api.saveTerminalAttachments(images.map((img) => ({ ...img })))
    : [];
  if (paths.length !== images.length) {
    throw new Error("部分附件未能写入终端草稿");
  }
  const threadMeta = untrack(() => state.threads?.find((t) => t.id === threadId));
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
    steerNow && untrack(() => !!state.running[threadId]) ? "steer" : true;
  const partitioned = supportsRichCli && paths.length > 0
    ? partitionAgyAttachmentPaths(paths)
    : null;
  const hasNativeImages = (partitioned?.nativeImagePaths.length ?? 0) > 0;
  if (options?.fromHomeAutoSend) {
    const candidate = hasNativeImages
      ? text.replace(/\r\n/g, "\n").trim()
      : formatTerminalPromptWithPaths(text, paths);
    if (
      (!candidate && !hasNativeImages) ||
      (candidate && (candidate.trimStart().startsWith("/") || /[\x00-\x09\x0b\x0c\x0e-\x1f\x7f]/.test(candidate)))
    ) {
      return "rejected";
    }
  }
  if (partitioned && hasNativeImages) {
    const cleanText = text.replace(/\r\n/g, "\n").trim();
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
            briefRef.current = await prepareTerminalPromptWithDelegateBrief(threadId, resolvedText);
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
      return "failed";
    }
    briefRef.current?.commit();
    return "sent";
  }
  const payload = formatTerminalPromptWithPaths(text, paths);
  if (!payload) return "failed";
  const isClearCmd = /^\/clear(?:\s|$)/i.test(payload.trim());
  let outboundPayload = payload;
  let preparedBrief: Awaited<ReturnType<typeof prepareTerminalPromptWithDelegateBrief>> | null = null;
  if (supportsRichCli && !isAgySlashUiCommand(payload)) {
    preparedBrief = await prepareTerminalPromptWithDelegateBrief(threadId, payload);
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
    return "failed";
  }
  preparedBrief?.commit();
  if (supportsRichCli && isClearCmd) {
    resetBriefSentRevision(threadId);
  }
  return "sent";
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
  const outcome = await sendTerminalPayload(item.threadId, tab, item.text, item.images, steerNow);
  return outcome === "sent";
}

async function dispatchBackgroundAutoSendDraft(threadId: string): Promise<boolean> {
  if (autoSendInFlight.has(threadId) || viewDispatchers.has(threadId)) return false;
  const tab = untrack(() => getTerminalGroup(`thread:${threadId}`).tabs()[0]);
  if (
    !tab ||
    tab.disposed ||
    tab.status() !== "running" ||
    tab.error?.() ||
    tab.terminal?.options?.disableStdin ||
    (tab.mirror && !tab.allowInitialAutoSend) ||
    !tab.cliReady ||
    !untrack(tab.cliReady)
  ) {
    return false;
  }
  const draft = takeSessionDraft(terminalDraftKey(threadId));
  if (!draft?.autoSend) {
    if (draft) saveSessionDraft(terminalDraftKey(threadId), draft.text, draft.images, false);
    return false;
  }
  autoSendInFlight.add(threadId);
  setTerminalAutoSendingThreads((ids) => {
    if (ids.has(threadId)) return ids;
    const next = new Set(ids);
    next.add(threadId);
    return next;
  });
  tab.allowInitialAutoSend = false;
  let sent = false;
  try {
    const outcome = await sendTerminalPayload(threadId, tab, draft.text, draft.images, false, {
      fromHomeAutoSend: true,
    });
    sent = outcome === "sent";
    if (sent) {
      markTerminalPromptDispatched(threadId);
    } else if (!peekSessionDraft(terminalDraftKey(threadId))) {
      // 未确认发送或命中安全拦截时保留原始草稿文本/附件，但关闭自动重发以避免重复提交。
      saveSessionDraft(terminalDraftKey(threadId), draft.text, draft.images, false);
    }
    return sent;
  } catch (error) {
    console.error("后台自动发送 CLI 首条草稿失败", error);
    if (!peekSessionDraft(terminalDraftKey(threadId))) {
      saveSessionDraft(terminalDraftKey(threadId), draft.text, draft.images, false);
    }
    return false;
  } finally {
    autoSendInFlight.delete(threadId);
    setTerminalAutoSendingThreads((ids) => {
      if (!ids.has(threadId)) return ids;
      const next = new Set(ids);
      next.delete(threadId);
      return next;
    });
  }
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

    // 未挂载 TerminalSessionView（如初始化完成前已切到别的标签页）的受管 CLI，
    // 在后台就绪（cliReady=true）后自动投递来自首页或换号接力的首条待发草稿。
    createEffect(() => {
      void terminalAutoDraftVersion();
      const mounted = mountedTerminalViewThreads();
      const held = terminalQueueHeldThreadIds();
      const busyThreads = terminalQueueBusyThreads();
      const pendingStart = terminalQueuePendingStartThreads();
      const sending = terminalAutoSendingThreads();
      const readyThreadIds: string[] = [];

      for (const tid of listAutoSendTerminalDraftThreadIds()) {
        if (
          mounted.has(tid) ||
          held.has(tid) ||
          state.running[tid] ||
          busyThreads.has(tid) ||
          pendingStart.has(tid) ||
          sending.has(tid)
        ) {
          continue;
        }
        const tab = getTerminalGroup(`thread:${tid}`).tabs()[0];
        if (
          !tab ||
          tab.disposed ||
          tab.status() !== "running" ||
          tab.error?.() ||
          tab.terminal?.options?.disableStdin ||
          (tab.mirror && !tab.allowInitialAutoSend)
        ) {
          continue;
        }
        const threadMeta = state.threads?.find((t) => t.id === tid);
        const mode = threadMeta?.terminalConfig?.mode;
        const isManagedCli =
          mode === "antigravity" ||
          mode === "devin" ||
          mode === "codex" ||
          tab.cliKind === "antigravity" ||
          tab.cliKind === "devin" ||
          tab.cliKind === "codex";
        if (!isManagedCli || !tab.cliReady || !tab.cliReady()) continue;
        readyThreadIds.push(tid);
      }
      return readyThreadIds;
    }, (readyThreadIds) => {
      if (readyThreadIds.length === 0) return;
      untrack(() => {
        for (const tid of readyThreadIds) void dispatchBackgroundAutoSendDraft(tid);
      });
    });
  });
}

startTerminalPromptQueueDispatcher();

registerTerminalReclaimGuard((threadId) => {
  if (state.running[threadId]) return true;
  if (untrack(terminalQueueBusyThreads).has(threadId)) return true;
  if (untrack(terminalQueuePendingStartThreads).has(threadId)) return true;
  if (untrack(terminalAutoSendingThreads).has(threadId)) return true;
  if (hasAutoSendTerminalDraft(threadId)) return true;
  if (untrack(terminalQueuedPrompts).some((item) => item.threadId === threadId)) return true;
  return false;
});
