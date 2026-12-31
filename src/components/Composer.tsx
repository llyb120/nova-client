import { VegaHandoff } from "./VegaHandoff";
import { useMobileDismiss } from "../starlink/mobileHistory";
import { isWebStarlinkMode } from "../starlink/env";
import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show, untrack } from "solid-js";
import { backgroundTasks, type BackgroundExit } from "../backgroundTasks";
import { api } from "../ipc";
import { rememberPromptDraft, takePromptDraft, saveSessionDraft, takeSessionDraft } from "../promptDraft";
import {
  promptHistory as globalPromptHistory,
  rememberPromptHistory,
  type PromptHistoryItem,
} from "../promptHistory";
import {
  dispatchQueuedPrompt,
  dispatchingQueueIds,
  dropQueuedPromptsMatching,
  enqueuePrompt,
  failedQueueIds,
  holdPromptQueue,
  queueHeldThreadIds,
  queuedPrompts,
  type QueuedPrompt,
  releasePromptQueue,
  removeQueuedPrompt,
} from "../promptQueue";
import { mountSessionShortcuts } from "../sessionShortcuts";
import { backgroundDeliveryNotice, liveModel } from "../processDisplay";
import { isPasteFilePathsShortcut, resolveClipboardFilePaths } from "../pasteFilePaths";
import {
  cancelTurn,
  createThreadViewAccessor,
  enabledAgentKinds,
  ensureModelOptions,
  ensurePeerModels,
  getOutputRate,
  modelChoices,
  pickThreadModel,
  resolveAvailableModel,
  refreshSlashCommands,
  removeCurrentThreadTeamSkill,
  sendPrompt,
  sendPromptTo,
  showToast,
  STAGE_COMMAND_PATTERN,
  state,
} from "../store";
import { isSupportedAgentKind, type AgentKind, type PromptImage } from "../types";
import { agentLabel } from "../utils";
import { ConfigSelects, stepModelEffort } from "./ConfigSelects";
import { fmtDuration, fmtTokens } from "./TurnGroup";
import { MobileChatSheet } from "./MobileChatSheet";
import { SessionDelegateBar } from "./SessionDelegateBar";
import { isMobileViewport, isTouchDevice } from "../responsive";
import { IconChevron, IconFile, IconPaperclip, IconSend, IconStop, IconUndo, IconX } from "./icons";
import { ATTACHMENTS_READING_MESSAGE, createImageAttachments, ImageAttachmentStrip } from "./ImageAttachmentStrip";
import { splitEffort, watchAltWheel } from "../modelEfforts";
import { createNoteFlow } from "./NoteFlow";
import { fitSlashMenuHeight } from "./slashMenuLayout";
import { getSlashSuggestions, type SlashSuggestion } from "./slashSuggestions";
import { resizeTextareaWithoutCollapse } from "../textareaAutoResize";

export interface ComposerSessionUsage {
  tokens: () => number;
  rawTokens: () => number;
  costText: () => string;
  title: () => string;
  badgeRef?: (el: HTMLSpanElement) => void;
}

export function Composer(props: { threadId?: string; focused?: boolean; vegaSource?: string; sessionUsage?: ComposerSessionUsage } = {}) {
  const threadId = () => props.threadId ?? state.currentId ?? "";
  const isFocused = () => props.focused !== false;
  const view = createThreadViewAccessor(threadId);
  let draftThreadId: string | null = untrack(() => threadId() || null);
  const initialDraft = takeSessionDraft(draftThreadId);
  const [text, setText] = createSignal(initialDraft?.text ?? "");
  const [cursor, setCursor] = createSignal(0);
  const [slashStart, setSlashStart] = createSignal<number | null>(null);
  const [activeSlashIndex, setActiveSlashIndex] = createSignal(0);
  const [historyOpen, setHistoryOpen] = createSignal(false);
  const [activeHistoryIndex, setActiveHistoryIndex] = createSignal(0);
  let textareaRef: HTMLTextAreaElement | undefined;
  let slashMenuRef: HTMLDivElement | undefined;
  let historyMenuRef: HTMLDivElement | undefined;
  let resizeFrame: number | undefined;
  let resizeForce = false;
  const resizeState = { measuredLength: 0 };
  let observedWidth = 0;
  let pasteAsPaths = false;
  let pastePathsSeq = 0;

  const flushInputResize = (force: boolean) => {
    resizeFrame = undefined;
    if (!textareaRef) return;
    resizeTextareaWithoutCollapse(textareaRef, resizeState, { force });
  };

  const resizeInput = (force = false) => {
    if (force) resizeForce = true;
    if (resizeFrame !== undefined) return;
    resizeFrame = requestAnimationFrame(() => {
      const forced = resizeForce;
      resizeForce = false;
      flushInputResize(forced);
    });
  };

  createEffect(text, () => resizeInput());

  onSettled(() => {
    if (!textareaRef) return;
    const ro = new ResizeObserver(() => {
      if (!textareaRef) return;
      // 只跟随宽度变化（分屏/缩放改变换行）；高度是本函数自己写的，再测一次就成了逐键抖动。
      const width = textareaRef.clientWidth;
      if (width === observedWidth) return;
      observedWidth = width;
      resizeInput(true);
    });
    observedWidth = textareaRef.clientWidth;
    ro.observe(textareaRef);
    // 窗口只改高度时宽度不变，但 max-height 跟着 48vh 变，需要重新量一次。
    const onWindowResize = () => resizeInput(true);
    window.addEventListener("resize", onWindowResize);
    return () => {
      ro.disconnect();
      window.removeEventListener("resize", onWindowResize);
    };
  });

  const insertShortcutText = (snippet: string, mayFocus: boolean): boolean => {
    if (!textareaRef || !isFocused()) return false;
    const focused = document.activeElement === textareaRef;
    // 焦点不在输入框：允许全局触发时先聚焦并追加到末尾；否则忽略（如其它输入框里的无修饰键输入）。
    if (!focused && !mayFocus) return false;
    const start = focused ? (textareaRef.selectionStart ?? text().length) : text().length;
    const end = focused ? (textareaRef.selectionEnd ?? start) : text().length;
    const next = `${text().slice(0, start)}${snippet}${text().slice(end)}`;
    const nextCursor = start + snippet.length;
    setText(next);
    setCursor(nextCursor);
    setHistoryOpen(false);
    queueMicrotask(() => {
      if (!textareaRef) return;
      textareaRef.focus();
      textareaRef.setSelectionRange(nextCursor, nextCursor);
      updateSlashState(textareaRef, true);
      resizeInput();
    });
    return true;
  };

  onCleanup(() => {
    if (resizeFrame !== undefined) cancelAnimationFrame(resizeFrame);
  });

  const attach = createImageAttachments({ enableFileDrop: true });
  onSettled(() => { attach.set(initialDraft?.images ?? []); });

  const running = () => !!(threadId() && state.running[threadId()]);
  // 运行中展示实际模型。历史轮次的临时模型不能覆盖下一条消息的手动选择。
  const [picked, setPicked] = createSignal(false);
  createEffect(() => [threadId(), running()], () => { setPicked(false); });
  const shownModel = () => {
    const live = picked() || !running() ? "" : liveModel(view.items());
    const model = view.model();
    return !live || model === live || model.startsWith(`${live}/`) ? model : live;
  };
  const [runClock, setRunClock] = createSignal(Date.now());
  // 从会话尾部向前找本轮 user 项作为计时起点。找不到返回 null 的两种情形：
  // - 尾部已是收尾的 turn（轮次未开始/已结束）；
  // - 后台运行会话的快照尚未加载完（尾部是工具/思考流，没有 user 项）。
  // 第二种绝不能回退 Date.now()，否则切到运行中的会话会从 0 重计；
  // 保持响应式读取 items，快照到达后自动得出真实起点。
  const runStartTs = createMemo<number | null>(() => {
    const tid = threadId();
    if (!tid || !state.running[tid]) return null;
    // 轮中引导（steer）会追加 user 项，但那是同一轮的补充：起点要取最后一条 turn
    // 之后最早的那条 user，否则每次引导计时都从 0 重来。
    let start: number | null = null;
    const items = view.items();
    for (let index = items.length - 1; index >= 0; index--) {
      const item = items[index];
      if (item.type === "turn") break;
      if (item.type === "user") start = item.ts;
    }
    return start;
  });
  createEffect(runStartTs, started => {
    if (started === null) return;
    setRunClock(Date.now());
    const timer = window.setInterval(() => setRunClock(Date.now()), 1_000);
    return () => window.clearInterval(timer);
  });
  const runElapsed = () => {
    const startedAt = runStartTs();
    if (startedAt === null) return "0:00";
    const seconds = Math.max(0, Math.floor((runClock() - startedAt) / 1_000));
    const hours = Math.floor(seconds / 3_600);
    const minutes = Math.floor((seconds % 3_600) / 60);
    const remainder = seconds % 60;
    return hours > 0
      ? `${hours}:${String(minutes).padStart(2, "0")}:${String(remainder).padStart(2, "0")}`
      : `${minutes}:${String(remainder).padStart(2, "0")}`;
  };
  // 共享采样器定时刷新，停顿时也会归零。
  const waitingForResults = createMemo(() => {
    if (!running()) return "";
    const items = view.items();
    for (let i = items.length - 1; i >= 0; i--) {
      const item = items[i];
      if (item.type === "turn") break;
      if (item.type === "system" && item.level === "task-wait") return item.text;
    }
    return "";
  });
  // 后台任务单独浮在输入框上方：会话记录里不再逐行插播「等待/已结束」状态。
  const [jobExits, setJobExits] = createSignal(new Map<number, BackgroundExit>());
  const background = createMemo(() => (running() ? backgroundTasks(view.items(), jobExits()) : []));
  const [showFinishedTasks, setShowFinishedTasks] = createSignal(false);
  const [stoppingTasks, setStoppingTasks] = createSignal(new Set<number>());
  const backgroundRunning = () => background().filter(task => task.running && !stoppingTasks().has(task.id)).length;
  const backgroundStopping = () => background().filter(task => task.running && stoppingTasks().has(task.id)).length;
  const backgroundUnknown = () => background().filter(task => task.exit === "unknown").length;
  const backgroundHidden = () => background().length - backgroundRunning() - backgroundUnknown();
  const visibleBackground = createMemo(() => background().filter(task => task.exit === "unknown" || (task.running && !stoppingTasks().has(task.id)) || showFinishedTasks()));
  // Reconcile real worker exits independently of the model consuming its
  // receipt. Ignore late IPC callbacks after a thread switch or turn end.
  let watchedTasks = new Set<number>();
  createEffect(() => [threadId(), running()] as const, () => {
    setShowFinishedTasks(false);
    setStoppingTasks(new Set<number>());
    setJobExits(new Map<number, BackgroundExit>());
    watchedTasks = new Set<number>();
  });
  const recordExit = (id: number, exit: BackgroundExit) => {
    if (exit === "exited" || exit === "timedOut" || exit === "cancelled" || exit === "unknown") {
      setJobExits(previous => new Map(previous).set(id, exit));
    }
  };
  // 后台交付可能没有可见的本轮 user 项，此时仍要刷新任务计时。
  createEffect(() => backgroundRunning() > 0 && runStartTs() === null, active => {
    if (!active) return;
    setRunClock(Date.now());
    const timer = window.setInterval(() => setRunClock(Date.now()), 1_000);
    return () => window.clearInterval(timer);
  });
  const stopBackgroundTask = async (id: number) => {
    const tid = threadId();
    if (!tid || stoppingTasks().has(id)) return;
    setStoppingTasks(previous => new Set(previous).add(id));
    const scope = watchedTasks;
    try {
      const exit = await api.cancelBackgroundTask(tid, id);
      if (scope === watchedTasks && tid === threadId()) recordExit(id, exit);
    } catch (error) {
      if (scope !== watchedTasks || tid !== threadId()) return;
      const current = background().find(task => task.id === id);
      if (!current || (!current.running && current.exit !== "unknown")) return;
      setStoppingTasks(previous => { const next = new Set(previous); next.delete(id); return next; });
      showToast(`停止后台任务失败：${error}`);
    }
  };
  const tokenSpeed = () => getOutputRate(threadId());
  const formatContextTokens = (value: number) =>
    new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 1 }).format(value);
  const noteFlow = createNoteFlow(running);
  const empty = () => !text().trim() && attach.images().length === 0;
  const providerName = () => agentLabel(view.agentKind());
  const backendAvailable = () => isSupportedAgentKind(view.agentKind());
  const retiredAgyChat = () => view.agentKind() === "antigravity";
  const simpleMode = () => !!state.settings?.simpleMode;
  // 仅 Lyra 支持运行中原生注入当前轮（steer）；Antigravity ACP 等后端需等本轮结束后自动发送。
  const supportsSteer = () => view.agentKind() === "lyra";
  const [stopDialogOpen, setStopDialogOpen] = createSignal(false);
  const requestStop = () => {
    const tid = threadId();
    if (!tid) return;
    if (currentQueuedPrompts().length > 0) holdPromptQueue(tid);
    void cancelTurn(undefined, false, tid);
  };

  mountSessionShortcuts({
    allowedActions: ["insertText"],
    onInsertText: insertShortcutText,
  });

  // 进行中 / 漫游会话不开放跨后端切换，退回当前后端单选；否则可在已启用后端间切换
  const isGuest = () =>
    (state.threads.find((t) => t.id === threadId())?.roamingRole ?? null) === "guest";
  createEffect(() => isGuest() || isWebStarlinkMode() ? [] : background(), tasks => {
    const tid = threadId();
    const scope = watchedTasks;
    for (const { id, running } of tasks) {
      if (!tid || !running || scope.has(id)) continue;
      scope.add(id);
      void api.watchBackgroundTask(tid, id).then(exit => {
        if (scope === watchedTasks && tid === threadId()) recordExit(id, exit);
      }, () => { /* A missing job is not proof of exit. Keep the normal receipt path. */ });
    }
  });
  const usesPeerModels = () => isGuest();
  const agentKinds = (): AgentKind[] =>
    !running() && !usesPeerModels() ? enabledAgentKinds() : [view.agentKind()];
  // 漫游 guest：模型选择用对端（host）的列表（本机模型对方可能没有）
  const guestModels = () => {
    const t = view.roamingPeer();
    return usesPeerModels() && t ? state.peerModels[t] : undefined;
  };
  const guestModelSource = (k: AgentKind) => guestModels()?.options[k] ?? null;
  // 会话页：按住 Alt 滚动滚轮按档调当前模型的思考强度（运行中禁止换模型，与选择器一致）。
  onSettled(() => watchAltWheel(delta => {
    const kind = view.agentKind();
    const source = usesPeerModels() ? guestModelSource(kind) : undefined;
    const current = view.model() || resolveAvailableModel(kind, "", source);
    const next = stepModelEffort(kind, current, delta, source);
    if (!next) return;
    setPicked(true);
    void pickThreadModel(kind, next);
  }, () => isFocused() && !running() && !simpleMode() && !document.querySelector(".session-profile-overlay")));
  // createMemo 会立即求值，必须在本地/漫游模型依赖初始化后创建。
  const contextUsage = createMemo(() => {
    const latestTurn = view.items().findLast(item => item.type === "turn" && item.contextTokens != null);
    const used = view.liveUsage()?.contextTokens ?? (latestTurn?.type === "turn" ? latestTurn.contextTokens : null);
    // 实际模型会带显示档位后缀，模型上限仍按列表里的基础模型读取。
    const model = shownModel().split(" · ")[0];
    const kind = view.agentKind();
    const source = usesPeerModels() ? guestModelSource(kind) : undefined;
    const choices = modelChoices(kind, source);
    const base = splitEffort(model, true)?.[0] ?? model;
    const choice = choices.find(item => item.value === model || (!model && !!item.value))
      ?? (model ? choices.find(item => (splitEffort(item.value, true)?.[0] ?? item.value) === base) : undefined);
    const limit = choice?._meta?.contextWindow;
    return {
      used: typeof used === "number" && Number.isFinite(used) && used >= 0 ? used : null,
      limit: typeof limit === "number" && Number.isFinite(limit) && limit > 0 ? limit : null,
    };
  });
  const cacheUsage = createMemo(() => {
    let input = 0, read = 0, reported = false;
    const live = running() && view.liveUsage() ? [view.liveUsage()!] : [];
    for (const usage of [...view.items().filter(item => item.type === "turn"), ...live]) {
      // inputTokens already includes the cache read/write subset. Never use
      // totalTokens (which also includes generated output) as the denominator.
      const totalInput = usage.inputTokens, cached = usage.cacheReadTokens;
      if (typeof totalInput !== "number" || !Number.isFinite(totalInput) || totalInput <= 0) continue;
      if (cached != null && (typeof cached !== "number" || !Number.isFinite(cached) || cached < 0 || cached > totalInput)) continue;
      input += totalInput;
      if (cached != null) { read += cached; reported = true; }
    }
    if (!reported || !Number.isFinite(input)) return null;
    return { input, read, rate: (read / input * 100).toFixed(1) };
  });
  // 只加载当前后端；其他后端在用户打开模型选择器时按需加载。
  createEffect(() => usesPeerModels() ? null : view.agentKind(), kind => {
    if (kind) void ensureModelOptions(kind);
  });
  // 漫游 guest：确保已拉取对端模型列表
  createEffect(() => usesPeerModels() ? view.roamingPeer() : null, peer => {
    if (peer) ensurePeerModels(peer);
  });
  const updateSlashState = (el = textareaRef, allowOpen = false) => {
    if (!el) return;
    const value = el.value;
    const pos = el.selectionStart ?? value.length;
    setCursor(pos);
    if (slashStart() === null && !allowOpen) {
      setSlashStart(null);
      return;
    }
    const prefix = value.slice(0, pos);
    const start = Math.max(prefix.lastIndexOf(" "), prefix.lastIndexOf("\n"), prefix.lastIndexOf("\t")) + 1;
    const token = prefix.slice(start);
    setSlashStart(token.startsWith("/") ? start : null);
  };

  const slashQuery = createMemo(() => {
    const start = slashStart();
    if (start === null) return null;
    return text().slice(start + 1, cursor()).toLowerCase();
  });

  const slashSuggestions = createMemo(() => {
    const query = slashQuery();
    if (query === null) return [];
    const kind = view.agentKind();
    return getSlashSuggestions(kind, state.slashCommands[kind], query);
  });
  useMobileDismiss(() => slashQuery() !== null, () => setSlashStart(null), "content");
  useMobileDismiss(historyOpen, () => setHistoryOpen(false), "content");

  createEffect(() => [slashSuggestions().length, activeSlashIndex()] as const, ([count, index]) => {
    if (index >= count) setActiveSlashIndex(Math.max(0, count - 1));
  });

  createEffect(() => [globalPromptHistory().length, activeHistoryIndex(), historyOpen()] as const, ([count, index, open]) => {
    if (index >= count) setActiveHistoryIndex(Math.max(0, count - 1));
    if (count === 0 && open) setHistoryOpen(false);
  });

  // 打开已有会话时，把后端保存的用户输入并入全局历史，供新会话页使用。
  createEffect(
    () => [threadId(), view.loadingThread()] as const,
    ([currentId, loadingThread]) => {
      // 缓存未命中时 currentId 会先于快照切换；等快照提交后只扫描一次，
      // 不再让每个流式 item 追加都全量遍历越来越长的 transcript。
      if (!currentId || loadingThread) return;
      for (const item of view.items()) {
        if (item.type === "user" && !backgroundDeliveryNotice(item.text)) {
          rememberPromptHistory(item.text, item.images ?? [], item.ts, `${currentId}:item:${item.id}`);
        }
      }
    },
  );

  createEffect(activeSlashIndex, () => {
    slashMenuRef
      ?.querySelector(".slash-item.active")
      ?.scrollIntoView({ block: "nearest" });
  });

  createEffect(activeHistoryIndex, () => {
    historyMenuRef
      ?.querySelector(".prompt-history-item.active")
      ?.scrollIntoView({ block: "nearest" });
  });

  // Slash / history menus open upward; clamp height to space above the composer.
  createEffect(() => {
    const slashOpen = slashQuery() !== null;
    const historyIsOpen = historyOpen();
    if (!slashOpen && !historyIsOpen) return;
    void slashSuggestions().length;
    void globalPromptHistory().length;
    return { slashOpen, historyIsOpen };
  }, menus => {
    if (!menus) return;
    const { slashOpen, historyIsOpen } = menus;
    const sync = () => {
      if (slashOpen) fitSlashMenuHeight(slashMenuRef);
      if (historyIsOpen) fitSlashMenuHeight(historyMenuRef, { maxHeight: 300 });
    };
    const frame = requestAnimationFrame(sync);
    const host = textareaRef?.closest(".composer, .home-composer");
    const ro = host instanceof HTMLElement ? new ResizeObserver(sync) : undefined;
    if (host instanceof HTMLElement) ro?.observe(host);
    window.addEventListener("resize", sync);
    return () => {
      cancelAnimationFrame(frame);
      ro?.disconnect();
      window.removeEventListener("resize", sync);
    };
  });

  createEffect(
    () => threadId(),
    (currentId, previousId) => {
      if (!currentId || previousId === undefined || currentId === previousId) return;
      saveSessionDraft(draftThreadId, text(), attach.images());
      rememberPromptDraft(text(), attach.images());
      draftThreadId = currentId;
      const draft = takeSessionDraft(currentId);
      setText(draft?.text ?? "");
      setCursor(draft?.text.length ?? 0);
      setSlashStart(null);
      setHistoryOpen(false);
      attach.set(draft?.images ?? []);
      // 换会话是整段替换：上一个会话留下的行内高度不能靠长度比较自己收回去。
      resizeInput(true);
    },
  );

  onCleanup(() => {
    saveSessionDraft(draftThreadId, text(), attach.images());
    rememberPromptDraft(text(), attach.images());
  });

  const currentQueuedPrompts = createMemo(() => {
    const currentId = threadId();
    return currentId ? queuedPrompts().filter((item) => item.threadId === currentId) : [];
  });
  const currentQueueHeld = createMemo(() => {
    const currentId = threadId();
    return !!(currentId && queueHeldThreadIds().has(currentId));
  });

  const clearInput = () => {
    setText("");
    setHistoryOpen(false);
    attach.clear();
    resizeState.measuredLength = 0;
    if (textareaRef) textareaRef.style.height = "";
  };

  const sendQueuedPromptNow = (item: QueuedPrompt, steerNow = false) => {
    if (steerNow && running() && !supportsSteer()) return;
    void dispatchQueuedPrompt(item, steerNow);
  };

  const withdrawQueuedPrompt = (item: QueuedPrompt) => {
    removeQueuedPrompt(item.id);
    const existing = text();
    const restored = existing.trim() ? `${item.text}\n${existing}` : item.text;
    setText(restored);
    attach.set([...item.images, ...attach.images()]);
    setHistoryOpen(false);
    setSlashStart(null);
    setCursor(restored.length);
    queueMicrotask(() => {
      textareaRef?.focus();
      textareaRef?.setSelectionRange(restored.length, restored.length);
      resizeInput();
    });
  };

  // Stage 独立启动，无需等待当前会话结束；普通提示词仍在运行中默认排队。
  const shouldQueue = (value: string) => running() && !STAGE_COMMAND_PATTERN.test(value);
  const submit = () => {
    if (attach.reading()) {
      showToast(ATTACHMENTS_READING_MESSAGE);
      return;
    }
    const value = text().trim();
    if (empty() || !backendAvailable()) return;
    const images = attach.images().map((image) => ({ ...image }));
    const currentId = threadId();
    if (!currentId) return;
    rememberPromptHistory(value, images);
    clearInput();
    if (shouldQueue(value)) {
      enqueuePrompt(currentId, value, images);
      return;
    }
    // 停止后重新输入同一条时，队列里通常还留着停止前排入的同一份内容；先撤下，
    // 否则它会在手动这轮结束后再自动投递一次，用户看到两条相同消息。
    dropQueuedPromptsMatching(currentId, value, images);
    // 解挂必须晚于本轮 running 置位（与 store 里「编辑历史消息重发」同样的问题）：
    // 提前解挂会让 dispatcher 在 running 置位前把队列里剩余的条目并发投递出去。
    const sendPromise = currentId === state.currentId
      ? sendPrompt(value, images)
      : sendPromptTo(currentId, value, images);
    void sendPromise.finally(() => releasePromptQueue(currentId));
  };

  const insertSlashSuggestion = (item: SlashSuggestion) => {
    const start = slashStart();
    if (start === null) return;
    const pos = cursor();
    const insert = item.insertText.endsWith(" ") ? item.insertText : `${item.insertText} `;
    const next = `${text().slice(0, start)}${insert}${text().slice(pos)}`;
    const nextCursor = start + insert.length;
    setText(next);
    setSlashStart(null);
    setCursor(nextCursor);
    queueMicrotask(() => {
      textareaRef?.focus();
      textareaRef?.setSelectionRange(nextCursor, nextCursor);
      resizeInput();
    });
  };

  const insertHistoryItem = (item: PromptHistoryItem) => {
    const nextCursor = item.text.length;
    setText(item.text);
    attach.set(item.images ?? []);
    setHistoryOpen(false);
    setSlashStart(null);
    setCursor(nextCursor);
    queueMicrotask(() => {
      textareaRef?.focus();
      textareaRef?.setSelectionRange(nextCursor, nextCursor);
      resizeInput();
    });
  };

  const restoreDraft = () => {
    const draft = takePromptDraft();
    if (!draft) return false;
    const nextCursor = draft.text.length;
    setText(draft.text);
    attach.set(draft.images);
    setHistoryOpen(false);
    setSlashStart(null);
    setCursor(nextCursor);
    queueMicrotask(() => {
      textareaRef?.focus();
      textareaRef?.setSelectionRange(nextCursor, nextCursor);
      resizeInput();
    });
    return true;
  };

  const insertClipboardFilePaths = (data?: DataTransfer | null) => {
    const seq = ++pastePathsSeq;
    void resolveClipboardFilePaths(data).then((paths) => {
      if (seq !== pastePathsSeq || paths.length === 0) return;
      insertShortcutText(paths.join("\n"), true);
    });
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (isPasteFilePathsShortcut(e)) {
      // WebView2 maps Ctrl+Shift+V to "paste as plain text" and strips file items;
      // preventDefault and read CF_HDROP natively instead of waiting for paste.
      e.preventDefault();
      e.stopPropagation();
      pasteAsPaths = true;
      insertClipboardFilePaths();
      queueMicrotask(() => {
        pasteAsPaths = false;
      });
      return;
    }
    const suggestions = slashSuggestions();
    const history = globalPromptHistory();
    if (historyOpen() && history.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setActiveHistoryIndex((i) => (i + 1) % history.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setActiveHistoryIndex((i) => (i - 1 + history.length) % history.length);
        return;
      }
      if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey && !e.isComposing)) {
        e.preventDefault();
        insertHistoryItem(history[activeHistoryIndex()] ?? history[0]);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setHistoryOpen(false);
        return;
      }
    }
    if (slashQuery() !== null && suggestions.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setActiveSlashIndex((i) => (i + 1) % suggestions.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setActiveSlashIndex((i) => (i - 1 + suggestions.length) % suggestions.length);
        return;
      }
      if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey && !e.isComposing)) {
        e.preventDefault();
        insertSlashSuggestion(suggestions[activeSlashIndex()] ?? suggestions[0]);
        return;
      }
    }
    if (e.key === "Escape" && slashQuery() !== null) {
      e.preventDefault();
      setSlashStart(null);
      return;
    }

    if (e.key === "ArrowDown" && empty() && restoreDraft()) {
      e.preventDefault();
      return;
    }
    if (e.key === "ArrowUp" && empty() && history.length > 0) {
      e.preventDefault();
      setSlashStart(null);
      setActiveHistoryIndex(0);
      setHistoryOpen(true);
      return;
    }
    if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
      // 手机/平板软键盘缺少 Shift+Enter，回车默认换行，改由发送按钮或 Ctrl/Cmd+Enter 提交。
      if (isTouchDevice() && !e.ctrlKey && !e.metaKey) return;
      e.preventDefault();
      if (attach.reading()) {
        showToast(ATTACHMENTS_READING_MESSAGE);
        return;
      }
      const firstQueued = currentQueuedPrompts()[0];
      if (empty() && firstQueued) {
        sendQueuedPromptNow(firstQueued, true);
        return;
      }
      submit();
    }
  };

  const onPaste = (e: ClipboardEvent) => {
    const asPaths = pasteAsPaths;
    pasteAsPaths = false;
    if (asPaths) {
      // Ctrl+Shift+V is the explicit "paste file paths" gesture; never add attachments.
      e.preventDefault();
      insertClipboardFilePaths(e.clipboardData);
      return;
    }

    attach.onPaste(e);
  };

  const onInput = (e: InputEvent) => {
    const el = e.currentTarget as HTMLTextAreaElement;
    const typedSlash = e.inputType === "insertText" && e.data === "/";
    const trackingSlash = slashStart() !== null;
    setText(el.value);
    noteFlow.bump();
    if (historyOpen()) setHistoryOpen(false);
    if (typedSlash) void refreshSlashCommands(view.agentKind());
    updateSlashState(el, typedSlash || trackingSlash);
  };

  const [more, setMore] = createSignal(false);
  const canDelegate = () => !!threadId() && !isGuest();
  const historyCacheLabel = () => view.hasPartialHistory() ? "输入缓存命中率（已加载记录）" : "输入缓存命中率（当前会话累计）";
  const hasUsage = () => running() || contextUsage() || cacheUsage() || (props.sessionUsage?.rawTokens() ?? 0) > 0;
  createEffect(() => [threadId(), isFocused(), isMobileViewport()], () => { setMore(false); });
  const options = () => (
    <>
      <Show when={!simpleMode()}>
        <div class="composer-bar-controls">
          <ConfigSelects
            agentKind={view.agentKind()}
            agentKinds={agentKinds()}
            model={shownModel()}
            modelSource={usesPeerModels() ? guestModelSource : undefined}
            onPickModel={(k, m) => { setPicked(true); void pickThreadModel(k, m); }}
            anchorTo={isMobileViewport() ? ".mobile-chat-sheet" : ".composer"}
            favorites
            disabled={running()}
          />
        </div>
      </Show>
      <Show when={hasUsage()}>
        <span class="composer-run-stats">
          <Show when={running()}>
            <span class="composer-run-dot" aria-hidden="true" />
            <span title={`本轮已运行 ${runElapsed()}`}>{runElapsed()}</span>
          </Show>
          <Show when={contextUsage()}>
            {usage => (
              <>
                <Show when={running()}><span class="composer-run-sep">·</span></Show>
                <span title={usage().used == null ? "上下文用量尚未上报" : `上下文 ${fmtTokens(usage().used!)} / ${usage().limit == null ? "未知上限" : fmtTokens(usage().limit!)} tokens（最近一次模型请求）`}>
                  上下文 {usage().used == null ? "—" : formatContextTokens(usage().used!)}/{usage().limit == null ? "—" : formatContextTokens(usage().limit!)}
                </span>
              </>
            )}
          </Show>
          <Show when={running()}>
            <span class="composer-run-sep">·</span>
            <Show when={waitingForResults()} fallback={
              <span title="实时输出速度：优先采用服务端 output tokens / 模型请求耗时（含 Thinking）；首次用量上报前为文本估算，不含工具执行等待。">
                ≈{tokenSpeed()} tok/s
              </span>
            }>{label => <span role="status" title="任务尚未结束；结果到达后自动续做，等待期间不请求模型，可补充或停止。">{label()}</span>}</Show>
          </Show>
          <Show when={running() || cacheUsage()}>
            <Show when={running() || contextUsage()}><span class="composer-run-sep">·</span></Show>
            <Show when={cacheUsage()} fallback={<span title="输入缓存命中率尚未上报" aria-label="输入缓存命中率尚未上报">—%</span>}>
              {usage => (
                <span title={`${historyCacheLabel()}：缓存读取 ${fmtTokens(usage().read)} / 全部输入 ${fmtTokens(usage().input)} tokens（含缓存读写，不含输出）；仅统计已上报用量，未提供缓存明细时按 0 计。`}
                  aria-label={`输入缓存命中率 ${usage().rate}%`}>
                  {usage().rate}%
                </span>
              )}
            </Show>
          </Show>
          <Show when={props.sessionUsage && props.sessionUsage.rawTokens() > 0}>
            <Show when={running() || contextUsage() || cacheUsage()}>
              <span class="composer-run-sep">·</span>
            </Show>
            <span
              ref={(el) => props.sessionUsage?.badgeRef?.(el)}
              class="chat-tokens composer-session-tokens"
              title={props.sessionUsage!.title()}
            >
              {fmtTokens(props.sessionUsage!.tokens())} tokens{props.sessionUsage!.costText()}
            </span>
          </Show>
        </span>
      </Show>
    </>
  );

  return (
    <Show when={!retiredAgyChat()} fallback={
      <div class="composer" role="status">旧 Antigravity ACP 会话仅供查阅。继续工作请新建会话并选择新 AGY provider。</div>
    }>
      <Show when={background().length > 0}>
        <section class="background-tasks" aria-label="后台任务">
          <div class="background-tasks-head">
            <span class="background-tasks-title">后台任务</span>
            <span class="background-tasks-count">{backgroundRunning() ? `${backgroundRunning()} 运行中`
              : backgroundStopping() ? `${backgroundStopping()} 停止中` : backgroundUnknown() ? "退出未确认" : "全部已结束"}</span>
            <Show when={backgroundHidden() > 0}>
              <button type="button" class="background-tasks-toggle" aria-expanded={showFinishedTasks() ? "true" : "false"}
                onClick={() => setShowFinishedTasks(!showFinishedTasks())}>
                {showFinishedTasks() ? "收起" : backgroundStopping() ? "查看已收起" : "查看已结束"} {backgroundHidden()}
                <IconChevron size={12} open={showFinishedTasks()} />
              </button>
            </Show>
          </div>
          <Show when={visibleBackground().length > 0}>
            <div class="background-tasks-list">
              <For each={visibleBackground()}>
                {task => (
                  <div class={["background-tasks-row", { running: task.running }]}>
                    <div class="background-tasks-content">
                      <span class="background-tasks-command" title={task.command}>{task.command || "（命令未记录）"}</span>
                      <Show when={task.running && task.progress}>
                        <span class="background-tasks-progress" title={task.progress}>{task.progress?.split(/\r?\n/).filter(line => line.trim()).slice(-2).join("\n")}</span>
                      </Show>
                    </div>
                    <span class="background-tasks-meta">{task.running
                      ? stoppingTasks().has(task.id) ? "停止中" : task.startedAt == null ? "运行中" : `运行 ${fmtDuration(Math.max(0, runClock() - task.startedAt)) || "0s"}`
                      : task.exit === "timedOut" ? "已超时" : task.exit === "cancelled" ? "已停止" : task.exit === "unknown" ? "退出未确认" : "已结束"} · #{task.id}</span>
                    <Show when={task.running}>
                      <button type="button" class="background-tasks-stop"
                        disabled={stoppingTasks().has(task.id) || isGuest()}
                        title={isGuest() ? "漫游任务请在执行端停止" : `停止后台任务 #${task.id}`}
                        aria-label={`停止后台任务 ${task.id}`} onClick={() => void stopBackgroundTask(task.id)}>
                        <IconStop size={12} />{stoppingTasks().has(task.id) ? "停止中" : "停止"}
                      </button>
                    </Show>
                  </div>
                )}
              </For>
            </div>
          </Show>
        </section>
      </Show>
      <Show when={currentQueuedPrompts().length > 0}>
        <div class="prompt-queue" aria-label="待发送提示词">
          <div class="prompt-queue-head">
            <span>待发送</span>
            <small>{currentQueueHeld() ? "已停止，可手动发送或撤回" : "当前任务结束后自动发送"}</small>
          </div>
          <For each={currentQueuedPrompts()}>
            {(item, index) => (
              <div
                class={["prompt-queue-item", { failed: failedQueueIds().has(item.id) }]}
              >
                <span class="prompt-queue-index">{index() + 1}</span>
                <span class="prompt-queue-text" title={item.text}>{item.text || "附件"}</span>
                <Show when={item.images.length > 0}>
                  <span class="prompt-history-attach" title={`${item.images.length} 个附件`}>
                    <IconFile size={12} />
                    {item.images.length}
                  </span>
                </Show>
                <button
                  type="button"
                  class="prompt-queue-action"
                  disabled={dispatchingQueueIds().has(item.id)}
                  onClick={() => withdrawQueuedPrompt(item)}
                  title="撤回到输入框"
                >
                  <IconUndo size={13} />
                  撤回
                </button>
                <button
                  type="button"
                  class="prompt-queue-action send-now"
                  disabled={dispatchingQueueIds().has(item.id) || (running() && !supportsSteer())}
                  onClick={() => sendQueuedPromptNow(item, true)}
                  title={
                    failedQueueIds().has(item.id)
                      ? "重试发送"
                      : running()
                        ? supportsSteer()
                          ? "立即作为引导发送"
                          : "等待当前轮次结束后自动发送"
                        : "立即发送"
                  }
                >
                  <IconSend size={13} />
                  {dispatchingQueueIds().has(item.id) ? "发送中" : "发送"}
                </button>
              </div>
            )}
          </For>
        </div>
      </Show>
    <div
      class={["composer", { "is-dragging": attach.dragging() }]}
    >
      <noteFlow.Notes />
      <ImageAttachmentStrip images={attach.images()} onRemove={attach.remove} />
      {/* 本会话通过 /team:<name> 显式追加的团队 skill：不对其他会话生效，可随时移出。 */}
      <Show when={view.teamSkills().length > 0}>
        <div class="composer-team-skills" aria-label="本会话团队 Skill">
          <span class="composer-team-skills-label">本会话团队 Skill</span>
          <For each={view.teamSkills()}>
            {(name) => (
              <span class="composer-team-skill">
                /team:{name}
                <button
                  type="button"
                  class="composer-team-skill-remove"
                  title={`从本会话移除 /team:${name}`}
                  aria-label={`从本会话移除 /team:${name}`}
                  onClick={() => void removeCurrentThreadTeamSkill(name, threadId() || undefined)}
                >
                  <IconX size={10} />
                </button>
              </span>
            )}
          </For>
        </div>
      </Show>
      <Show when={slashQuery() !== null}>
        <div ref={slashMenuRef} class="slash-menu">
          <div class="slash-menu-head">
            {providerName()} commands
          </div>
          <Show
            when={slashSuggestions().length > 0}
            fallback={<div class="slash-empty">暂无可用项</div>}
          >
            <For each={slashSuggestions()}>
              {(item, index) => (
                <button
                  type="button"
                  class={{ "slash-item": true, active: index() === activeSlashIndex() }}
                  onMouseEnter={() => setActiveSlashIndex(index())}
                  onMouseDown={(e) => {
                    e.preventDefault();
                    insertSlashSuggestion(item);
                  }}
                >
                  <span class="slash-title">{item.title}</span>
                  <span class="slash-detail">{item.detail}</span>
                  <span class="slash-kind">{item.kind}</span>
                </button>
              )}
            </For>
          </Show>
        </div>
      </Show>
      <Show when={historyOpen()}>
        <div ref={historyMenuRef} class="slash-menu prompt-history-menu">
          <div class="slash-menu-head">历史输入</div>
          <For each={globalPromptHistory()}>
            {(item, index) => (
              <button
                type="button"
                class={{ "prompt-history-item": true, active: index() === activeHistoryIndex() }}
                onMouseEnter={() => setActiveHistoryIndex(index())}
                onMouseDown={(e) => {
                  e.preventDefault();
                  insertHistoryItem(item);
                }}
              >
                <span class="prompt-history-text">{item.text}</span>
                <Show when={item.images.length > 0}>
                  <span class="prompt-history-attach" title={`${item.images.length} 个附件`}>
                    <IconFile size={12} />
                    {item.images.length}
                  </span>
                </Show>
              </button>
            )}
          </For>
        </div>
      </Show>
      <div class="composer-input-wrap">
        <textarea
          ref={textareaRef}
          class="composer-input"
          placeholder={
            !backendAvailable()
              ? `${providerName()}：迁移未完成，在下方模型选择器选择 Lyra 模型即可改绑并保留历史`
              : isTouchDevice()
              ? running() ? "输入新消息，点发送加入队列" : `给 ${providerName()} 下达任务，回车换行`
              : running()
              ? supportsSteer()
                ? `${providerName()} 正在工作…输入并回车加入队列；输入为空时回车可立即引导`
                : `${providerName()} 正在工作…输入并回车加入队列，任务结束后自动发送`
              : `给 ${providerName()} 下达任务，Enter 发送，Shift+Enter 换行，可粘贴或拖入文件`
          }
          value={text()}
          onInput={onInput}
          onKeyDown={onKeyDown}
          onClick={(e) => updateSlashState(e.currentTarget)}
          onKeyUp={(e) => updateSlashState(e.currentTarget)}
          onPaste={onPaste}
          rows={3}
        />
      </div>
      <div class="composer-bar">
        <Show when={isMobileViewport()} fallback={options()}>
          <Show when={!simpleMode() || hasUsage() || canDelegate()}>
            <button type="button" class="mobile-options-trigger" aria-haspopup="dialog"
              aria-expanded={more() ? "true" : "false"} onClick={() => setMore(true)}>更多</button>
            <Show when={more()}>
              <MobileChatSheet title="会话操作" onClose={() => setMore(false)}>
                <div class="mobile-composer-options">
                  {options()}
                  <Show when={canDelegate()}><SessionDelegateBar threadId={threadId()} /></Show>
                </div>
              </MobileChatSheet>
            </Show>
          </Show>
        </Show>
        <div class="composer-actions">
          <Show when={props.vegaSource}><VegaHandoff source={props.vegaSource} /></Show>
          <Show when={isWebStarlinkMode()}>
            <button
              type="button"
              class="composer-btn attach"
              onClick={() => void attach.pickFiles()}
              title="添加图片或文件附件"
              aria-label="添加附件"
            >
              <IconPaperclip size={15} />
            </button>
          </Show>
          <span class={["composer-stop-slot", { hidden: !running() }]}>
            <button
              class="composer-btn stop"
              onClick={requestStop}
              title="停止"
              disabled={!running()}
            >
              <IconStop size={16} />
            </button>
          </span>
          <button
            class="composer-btn send"
            disabled={empty() || !backendAvailable() || attach.reading()}
            onClick={submit}
            title={attach.reading() ? ATTACHMENTS_READING_MESSAGE : !backendAvailable() ? "后端未识别或迁移未完成：先在模型选择器选择 Lyra 模型" : shouldQueue(text().trim()) ? "加入提示词队列" : "发送"}
          >
            <IconSend size={16} />
          </button>
        </div>
      </div>
    </div>
    </Show>
  );
}
