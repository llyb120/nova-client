import { listen } from "@tauri-apps/api/event";
import { confirm, message } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, onCleanup, onSettled, Show, untrack } from "solid-js";
import {
  buildAgyAskKeySteps,
  buildAgyAskSkipSteps,
  clampAgySplitRatio,
  DEFAULT_AGY_SPLIT_RATIO,
  deriveAgyBackgroundTasks,
  deriveAgySwarmDisplay,
  detectDroppedFirstChar,
  findActivePendingAgyAsk,
  formatAgyPromptAfterImagePaste,
  formatTerminalPromptWithPaths,
  isAgySlashUiCommand,
  loadAgySplitRatio,
  mergeAgyTurnsWithOptimistic,
  partitionAgyAttachmentPaths,
  reconcileOptimisticTurns,
  saveAgySplitRatio,
  type AgyAskSubmissionItem,
  type OptimisticAgyTurn,
  type TerminalKeyStep,
  type TerminalSendAttachments,
} from "../agyTerminalPrompt";
import { api } from "../ipc";
import {
  prepareTerminalPromptWithDelegateBrief,
  resetBriefSentRevision,
} from "../orchestrator";
import { hasTerminalDraft } from "../promptDraft";
import {
  modelChoices,
  parseStageInput,
  refreshAntigravityQuota,
  refreshCodexQuota,
  refreshThreads,
  searchReveal,
  setSearchReveal,
  setState,
  showToast,
  STAGE_COMMAND_PATTERN,
  startStageThread,
  state,
} from "../store";
import {
  dispatchTerminalQueuedPrompt,
  enqueueTerminalPrompt,
  holdTerminalPromptQueue,
  isTerminalPromptPendingStart,
  markTerminalPromptDispatched,
  registerTerminalQueueDispatcher,
  releaseTerminalPromptQueue,
  removeTerminalQueuedPrompt,
  setTerminalQueueViewBusy,
  terminalQueueDispatchingIds,
  terminalQueueFailedIds,
  terminalQueueHeldThreadIds,
  terminalQueuedPrompts,
  type TerminalQueuedPrompt,
} from "../terminalPromptQueue";
import {
  closeTerminalTab,
  createTerminalTab,
  getTerminalGroup,
  sendTerminalCancel,
  sendTerminalInput,
  sendTerminalKeySteps,
  sendTerminalSwarmBoardToggle,
  waitForTerminalIdleSettle,
  type TerminalTab,
} from "../terminalSessions";
import type { AgyAskBlock, AgySwarmState, AgyTurn, PromptImage } from "../types";
import { terminalCliLabel } from "../utils";
import { AntigravityQuotaBadge } from "./AntigravityQuotaBadge";
import { CodexQuotaBadge } from "./CodexQuotaBadge";
import { SessionDelegateBar } from "./SessionDelegateBar";
import { StageRail } from "./StageRail";
import { TerminalAgyHandoffPicker } from "./TerminalAgyHandoffPicker";
import { TerminalCodexHandoffPicker } from "./TerminalCodexHandoffPicker";
import {
  isRunningAgyPhase,
  TerminalAgyConversation,
  type AgyAgentPhase,
  type TerminalAgyConversationHandle,
} from "./TerminalAgyConversation";
import { TerminalComposer } from "./TerminalComposer";
import {
  registerCurrentSessionActions,
  reportThreadCliLive,
  unregisterCurrentSessionActions,
} from "../sessionTabsStore";
import "./HtmlTurn.css";
import WorkspaceTerminal, { type TerminalAgentTone } from "./WorkspaceTerminal";
import { IconStopwatch } from "./icons";

export default function TerminalSessionView(props: { threadId: string }) {
  const currentMeta = () => state.threads.find((thread) => thread.id === props.threadId);
  const cwd = () => state.cwd || currentMeta()?.cwd || "";
  const title = () => state.title || currentMeta()?.title || "终端";
  const isAgyMode = () => currentMeta()?.terminalConfig?.mode === "antigravity";
  const isDevinMode = () => currentMeta()?.terminalConfig?.mode === "devin";
  const isCodexMode = () => currentMeta()?.terminalConfig?.mode === "codex";
  const isManagedCliMode = () => isAgyMode() || isDevinMode() || isCodexMode();
  const agyAccountId = () => currentMeta()?.terminalConfig?.agyAccountId;
  const codexAccountId = () => currentMeta()?.terminalConfig?.codexAccountId;
  const cliKind = () =>
    isAgyMode() || !!agyAccountId() || !!currentMeta()?.agyConversationId
      ? ("antigravity" as const)
      : isDevinMode() || !!currentMeta()?.devinSessionId
        ? ("devin" as const)
        : isCodexMode() || !!codexAccountId() || !!currentMeta()?.codexSessionId
          ? ("codex" as const)
          : null;
  const isAgySession = () => cliKind() === "antigravity";
  const isDevinSession = () => cliKind() === "devin";
  const isCodexSession = () => cliKind() === "codex";
  const isCliSession = () => cliKind() !== null;
  const cliDisplayName = () => terminalCliLabel(cliKind());
  const cliConversationId = () =>
    isDevinSession()
      ? currentMeta()?.devinSessionId
      : isCodexSession()
        ? currentMeta()?.codexSessionId
        : currentMeta()?.agyConversationId;
  const hasForwardedDraft = untrack(() => hasTerminalDraft(props.threadId));
  const showComposer = () => isCliSession() || hasForwardedDraft;
  const agyBypass = () => currentMeta()?.terminalConfig?.bypassPermissions !== false;
  const agyModel = () => currentMeta()?.terminalConfig?.model?.trim() || "";
  const [devinModelLabels, setDevinModelLabels] = createSignal<Record<string, string>>({});
  const [codexModelLabels, setCodexModelLabels] = createSignal<Record<string, string>>({});
  const agyModelLabel = () => {
    const id = agyModel();
    if (!id) return "";
    return modelChoices("antigravity").find((m) => m.value === id)?.name || id;
  };
  const devinModelLabel = () => {
    const id = agyModel();
    if (!id) return "";
    return devinModelLabels()[id] || id;
  };
  const codexModelLabel = () => {
    const id = agyModel();
    if (!id) return "";
    return codexModelLabels()[id] || id;
  };
  const agyStatusSummary = () => {
    const parts = ["Antigravity CLI"];
    if (agyAccountId()) {
      const account = state.antigravityAccounts?.accounts.find((acc) => acc.id === agyAccountId());
      parts.push(account?.label || account?.email || "独立账号");
    }
    const modelText = agyLiveModelLabel() || agyModelLabel();
    if (modelText) parts.push(modelText);
    if (agyBypass()) parts.push("Bypass 模式");
    return parts.join(" · ");
  };
  const devinStatusSummary = () => {
    const parts = ["Devin CLI"];
    const modelText = agyLiveModelLabel() || devinModelLabel();
    if (modelText) parts.push(modelText);
    if (agyBypass()) parts.push("Bypass 模式");
    return parts.join(" · ");
  };
  const codexStatusSummary = () => {
    const parts = ["Codex CLI"];
    if (codexAccountId()) {
      const account = state.codexAccounts?.accounts.find((acc) => acc.id === codexAccountId());
      parts.push(account?.label || account?.email || "独立账号");
    }
    const modelText = agyLiveModelLabel() || codexModelLabel();
    if (modelText) parts.push(modelText);
    if (agyBypass()) parts.push("Bypass 模式");
    return parts.join(" · ");
  };
  const initCommand = () => {
    if (isManagedCliMode()) return "";
    const cfg = currentMeta()?.terminalConfig;
    return cfg != null ? (cfg.initCommand ?? "") : (state.settings?.terminalInitCommand ?? "");
  };
  const [starUpdating, setStarUpdating] = createSignal(false);
  const [agyPhase, setAgyPhase] = createSignal<AgyAgentPhase | null>(null);
  const [agyLiveTaskCount, setAgyLiveTaskCount] = createSignal<number | null>(null);
  const [agyLiveSubagentCount, setAgyLiveSubagentCount] = createSignal<number | null>(null);
  const [agyCoordinatorBusy, setAgyCoordinatorBusy] = createSignal(false);
  const [agyHasSwarm, setAgyHasSwarm] = createSignal(false);
  const [agyLiveModelLabel, setAgyLiveModelLabel] = createSignal<string | null>(null);
  const [agySwarm, setAgySwarm] = createSignal<AgySwarmState | null>(null);
  const [idleSessionId, setIdleSessionId] = createSignal<string>();
  const [settledIdleSessionId, setSettledIdleSessionId] = createSignal<string>();
  const [terminalInteracted, setTerminalInteracted] = createSignal(false);
  const [phaseListenerReady, setPhaseListenerReady] = createSignal(false);
  const [phaseSessionId, setPhaseSessionId] = createSignal<string>();
  let phaseRevision = 0;
  let disposedView = false;
  let stoppingSwarm = false;
  const [completedOnce, setCompletedOnce] = createSignal(false);
  const [splitOpen, setSplitOpen] = createSignal(true);
  const showWorldline = () => isCliSession() && splitOpen();
  const [splitRatio, setSplitRatio] = createSignal(loadAgySplitRatio());
  const [draggingSplit, setDraggingSplit] = createSignal(false);
  const [dragPreviewRatio, setDragPreviewRatio] = createSignal<number | null>(null);
  const [agyTurns, setAgyTurns] = createSignal<AgyTurn[]>([]);
  const [turnsLoadedThreadId, setTurnsLoadedThreadId] = createSignal<string | null>(null);
  let convRef: TerminalAgyConversationHandle | null = null;
  const [convEpoch, setConvEpoch] = createSignal(0);
  const bindConvHandle = (handle: TerminalAgyConversationHandle | null) => {
    convRef = handle;
    if (handle) setConvEpoch((n) => n + 1);
  };
  const [optimisticByThread, setOptimisticByThread] = createSignal<Record<string, OptimisticAgyTurn[]>>({});
  const [worldlineHintTurn, setWorldlineHintTurn] = createSignal(0);
  const [submittingAskKey, setSubmittingAskKey] = createSignal<string | null>(null);
  const [touchedAskKey, setTouchedAskKey] = createSignal<string | null>(null);
  let workspaceRef: HTMLDivElement | undefined;
  let terminalBodyRef: HTMLDivElement | undefined;
  let turnRequestSeq = 0;
  let swarmRequestSeq = 0;
  let optimisticSeq = 0;
  let optimisticPruneTimer: number | undefined;
  let optimisticStaleTimer: number | undefined;
  let askSubmitTimer: number | undefined;
  let stopSplitDrag: (() => void) | undefined;
  let lastSentPrompt: {
    threadId: string;
    payload: string;
    sentAt: number;
    diagnostics: ReturnType<TerminalTab["getInputDiagnostics"]>;
  } | null = null;

  const clearOptimisticTimers = () => {
    if (optimisticPruneTimer !== undefined) {
      window.clearTimeout(optimisticPruneTimer);
      optimisticPruneTimer = undefined;
    }
    if (optimisticStaleTimer !== undefined) {
      window.clearTimeout(optimisticStaleTimer);
      optimisticStaleTimer = undefined;
    }
  };

  const pruneOptimisticForThread = (tid: string, turns: AgyTurn[]) => {
    setOptimisticByThread((prev) => {
      const list = prev[tid];
      if (!list || list.length === 0) return prev;
      const nextList = reconcileOptimisticTurns(turns, list);
      if (nextList.length === list.length) return prev;
      const next = { ...prev };
      if (nextList.length === 0) delete next[tid];
      else next[tid] = nextList;
      return next;
    });
  };

  const clearOptimisticForThread = (tid: string) => {
    setOptimisticByThread((prev) => {
      if (!prev[tid]?.length) return prev;
      const next = { ...prev };
      delete next[tid];
      return next;
    });
  };

  const scheduleOptimisticPrune = (tid: string, delayMs = 1500) => {
    if (optimisticPruneTimer !== undefined) window.clearTimeout(optimisticPruneTimer);
    optimisticPruneTimer = window.setTimeout(() => {
      optimisticPruneTimer = undefined;
      if (!disposedView) clearOptimisticForThread(tid);
    }, delayMs);
  };

  const scheduleOptimisticStaleFallback = (tid: string, delayMs = 6000) => {
    if (optimisticStaleTimer !== undefined) window.clearTimeout(optimisticStaleTimer);
    optimisticStaleTimer = window.setTimeout(() => {
      optimisticStaleTimer = undefined;
      if (disposedView || untrack(() => props.threadId) !== tid) return;
      if (!isRunningAgyPhase(untrack(agyPhase)) && !untrack(() => !!state.running[tid])) {
        clearOptimisticForThread(tid);
      }
    }, delayMs);
  };

  const activeTerminalTab = () => getTerminalGroup(`thread:${props.threadId}`).tabs()[0];

  const syncCliPhaseFromBackend = (tid: string, tab: TerminalTab | undefined, isCancelled?: () => boolean) => {
    if (!tab || tab.status() !== "running") return;
    const revision = phaseRevision;
    void api.getTerminalCliState(tid, tab.id)
      .then((runtime) => {
        if (
          disposedView ||
          isCancelled?.() ||
          revision !== phaseRevision ||
          untrack(() => props.threadId) !== tid ||
          untrack(activeTerminalTab) !== tab
        ) {
          return;
        }
        const prev = untrack(agyPhase);
        const phase = runtime?.phase ?? null;
        if (runtime) {
          if (typeof runtime.taskCount === "number" && Number.isFinite(runtime.taskCount)) {
            setAgyLiveTaskCount(Math.max(0, Math.floor(runtime.taskCount)));
          }
          if (typeof runtime.subagentCount === "number" && Number.isFinite(runtime.subagentCount)) {
            setAgyLiveSubagentCount(Math.max(0, Math.floor(runtime.subagentCount)));
          }
          setAgyCoordinatorBusy(!!runtime.coordinatorBusy);
          if (runtime.hasSwarm) setAgyHasSwarm(true);
          if (runtime.modelLabel) setAgyLiveModelLabel(runtime.modelLabel);
        }
        if (!phase) {
          if (!untrack(() => !!state.running[tid])) {
            setAgyPhase(null);
            setAgyCoordinatorBusy(false);
            if (isRunningAgyPhase(prev)) scheduleOptimisticPrune(tid);
          }
          return;
        }
        if (phase === "idle" || phase === "working" || phase === "tool_use" || phase === "reviewing" || phase === "error") {
          if (isRunningAgyPhase(phase)) {
            clearOptimisticTimers();
            tab.setCliReady?.(true);
          } else if (isRunningAgyPhase(prev)) {
            if (phase === "error") {
              holdTerminalPromptQueue(tid);
            }
            scheduleOptimisticPrune(tid);
          }
          setPhaseSessionId(tab.id);
          setAgyPhase(phase);
          setIdleSessionId(phase === "idle" ? tab.id : undefined);
        }
      })
      .catch(() => {});
  };

  onCleanup(() => {
    disposedView = true;
    stopSplitDrag?.();
    clearOptimisticTimers();
    if (askSubmitTimer !== undefined) {
      window.clearTimeout(askSubmitTimer);
      askSubmitTimer = undefined;
    }
  });

  createEffect(
    () => props.threadId,
    (tid) => {
      const running = untrack(() => !!state.running[tid]);
      setAgyPhase(running ? "working" : null);
      setPhaseSessionId(undefined);
      setIdleSessionId(undefined);
      setAgyLiveTaskCount(null);
      setAgyLiveSubagentCount(null);
      setAgyCoordinatorBusy(running);
      setAgyHasSwarm(false);
      setAgyLiveModelLabel(null);
      setAgySwarm(null);
      setCompletedOnce(false);
    },
  );

  // 先订阅再取当前 PTY 的快照：首个 idle 只广播一次，不能落在查询与订阅之间。
  createEffect(
    () => [props.threadId, activeTerminalTab(), activeTerminalTab()?.status(), phaseListenerReady()] as const,
    ([tid, tab, status, listening]) => {
      if (!tab || status !== "running" || !listening) return;
      let cancelled = false;
      syncCliPhaseFromBackend(tid, tab, () => cancelled);
      return () => { cancelled = true; };
    },
  );

  // 兜底同步全局 acp:turn 驱动的 state.running：即使视图切换挂载时漏掉了 terminal:agy-state，
  // 也不会让 agyPhase 永久卡在 working、导致后续消息全部进队列或误发 Alt+M。
  createEffect(
    () => [props.threadId, !!state.running[props.threadId]] as const,
    ([tid, running], prev) => {
      if (running) {
        clearOptimisticTimers();
        if (!isRunningAgyPhase(untrack(agyPhase))) {
          setCompletedOnce(false);
          setIdleSessionId(undefined);
          setAgyPhase("working");
        }
        return;
      }
      if (prev && prev[0] === tid && prev[1]) {
        if (isRunningAgyPhase(untrack(agyPhase))) {
          scheduleOptimisticPrune(tid);
        }
        syncCliPhaseFromBackend(tid, untrack(activeTerminalTab));
      }
    },
  );

  createEffect(
    () => [isDevinSession(), agyModel()] as const,
    ([devin, modelId]) => {
      if (!devin || !modelId || untrack(devinModelLabels)[modelId]) return;
      void api.getDevinTerminalModels(false)
        .then((opts) => {
          const map: Record<string, string> = {};
          for (const opt of opts?.configOptions?.[0]?.options ?? []) {
            if (opt?.value) map[opt.value] = opt.name || opt.value;
          }
          setDevinModelLabels(map);
        })
        .catch(() => {});
    },
  );

  createEffect(
    () => [isCodexSession(), agyModel()] as const,
    ([codex, modelId]) => {
      if (!codex || !modelId || untrack(codexModelLabels)[modelId]) return;
      void api.getCodexTerminalModels(false)
        .then((opts) => {
          const map: Record<string, string> = {};
          for (const opt of opts?.configOptions?.[0]?.options ?? []) {
            if (opt?.value) map[opt.value] = opt.name || opt.value;
          }
          setCodexModelLabels(map);
        })
        .catch(() => {});
    },
  );

  createEffect(
    () => [props.threadId, cliConversationId(), isCliSession()] as const,
    ([tid, , cli]) => {
      if (!cli) {
        setAgyTurns([]);
        setTurnsLoadedThreadId(null);
        return;
      }
      setTurnsLoadedThreadId((prev) => (prev === tid ? prev : null));
      const seq = ++turnRequestSeq;
      void api.getAgyTerminalTurns(tid)
        .then((turns) => {
          if (seq !== turnRequestSeq || props.threadId !== tid) return;
          setAgyTurns(turns);
          setTurnsLoadedThreadId(tid);
          pruneOptimisticForThread(tid, turns);
        })
        .catch(() => {
          if (seq !== turnRequestSeq || props.threadId !== tid) return;
          setAgyTurns([]);
          setTurnsLoadedThreadId(tid);
        });
    },
  );

  createEffect(
    () => [props.threadId, cliConversationId(), isAgySession()] as const,
    ([tid, , agy]) => {
      if (!agy) {
        setAgySwarm(null);
        return;
      }
      const seq = ++swarmRequestSeq;
      void api.getAgyTerminalSwarm(tid)
        .then((swarm) => {
          if (seq !== swarmRequestSeq || props.threadId !== tid) return;
          setAgySwarm(swarm ?? null);
          if (swarm) setAgyHasSwarm(true);
        })
        .catch(() => {
          if (seq !== swarmRequestSeq || props.threadId !== tid) return;
          setAgySwarm(null);
        });
    },
  );

  // 会话搜索点击命中：自动展开世界线分屏，待目标 CLI 会话轮次加载完成后滚动并高亮命中内容。
  createEffect(
    () => {
      const hit = searchReveal();
      if (!hit || hit.threadId !== props.threadId || !isCliSession()) return null;
      return {
        hit,
        open: splitOpen(),
        epoch: convEpoch(),
        loaded: turnsLoadedThreadId() === props.threadId,
      };
    },
    (target) => {
      if (!target) return;
      if (!target.open) {
        setSplitOpen(true);
        return;
      }
      const handle = convRef;
      if (!handle || !target.loaded) return;
      setSearchReveal(null);
      const { hit } = target;
      queueMicrotask(() => {
        if (props.threadId === hit.threadId && handle === convRef) {
          handle.revealMatch(hit.itemId, hit.query);
        }
      });
    },
  );

  onSettled(() => {
    let disposed = false;
    const terminalBody = terminalBodyRef;
    const cancelAutoSend = () => setTerminalInteracted(true);
    const onTerminalKeyDown = (e: KeyboardEvent) => {
      setTerminalInteracted(true);
      const key = untrack(activeAskKey);
      if (!key) return;
      if (e.key === "Shift" || e.key === "Control" || e.key === "Alt" || e.key === "Meta") return;
      if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "c" && activeTerminalTab()?.terminal.hasSelection()) {
        return;
      }
      setTouchedAskKey(key);
    };
    const onTerminalPaste = () => {
      setTerminalInteracted(true);
      const key = untrack(activeAskKey);
      if (key) setTouchedAskKey(key);
    };
    terminalBody?.addEventListener("keydown", onTerminalKeyDown, true);
    terminalBody?.addEventListener("paste", onTerminalPaste, true);
    terminalBody?.addEventListener("pointerdown", cancelAutoSend, true);
    let unlistenState: (() => void) | undefined;
    let unlistenTurns: (() => void) | undefined;
    let unlistenSwarm: (() => void) | undefined;
    void listen<{
      threadId: string;
      sessionId: string;
      state: AgyAgentPhase;
      taskCount?: number;
      subagentCount?: number;
      coordinatorBusy?: boolean;
      hasSwarm?: boolean;
      modelLabel?: string;
    }>(
      "terminal:agy-state",
      (event) => {
        if (disposed || event.payload.threadId !== props.threadId || event.payload.sessionId !== activeTerminalTab()?.id) return;
        phaseRevision++;
        const tid = event.payload.threadId;
        const next = event.payload.state;
        const prev = untrack(agyPhase);
        if (typeof event.payload.taskCount === "number" && Number.isFinite(event.payload.taskCount)) {
          setAgyLiveTaskCount(Math.max(0, Math.floor(event.payload.taskCount)));
        }
        if (typeof event.payload.subagentCount === "number" && Number.isFinite(event.payload.subagentCount)) {
          setAgyLiveSubagentCount(Math.max(0, Math.floor(event.payload.subagentCount)));
        }
        if (typeof event.payload.coordinatorBusy === "boolean") {
          setAgyCoordinatorBusy(event.payload.coordinatorBusy);
        } else if (!isRunningAgyPhase(next)) {
          setAgyCoordinatorBusy(false);
        }
        if (typeof event.payload.hasSwarm === "boolean" && event.payload.hasSwarm) {
          setAgyHasSwarm(true);
        }
        if (typeof event.payload.modelLabel === "string" && event.payload.modelLabel.trim()) {
          setAgyLiveModelLabel(event.payload.modelLabel.trim());
        }
        if (isRunningAgyPhase(next)) {
          setCompletedOnce(false);
          clearOptimisticTimers();
        } else if (next === "idle" && isRunningAgyPhase(prev)) {
          setCompletedOnce(true);
          if (untrack(isAgySession)) {
            void refreshAntigravityQuota(false, untrack(agyAccountId));
          } else if (untrack(isCodexSession)) {
            void refreshCodexQuota(false, untrack(codexAccountId));
          }
          scheduleOptimisticPrune(tid);
        } else if (next === "error") {
          setCompletedOnce(false);
          if (isRunningAgyPhase(prev)) {
            holdTerminalPromptQueue(tid);
          }
          scheduleOptimisticPrune(tid);
        }
        setPhaseSessionId(event.payload.sessionId);
        setIdleSessionId(next === "idle" ? event.payload.sessionId : undefined);
        setAgyPhase(next);
      },
    )
      .then((dispose) => {
        if (disposed) {
          dispose();
        } else {
          unlistenState = dispose;
          setPhaseListenerReady(true);
        }
      })
      .catch(() => {});
    void listen<{ threadId: string; conversationId: string; turns: AgyTurn[] }>(
      "terminal:agy-turns",
      (event) => {
        if (disposed || event.payload.threadId !== props.threadId) return;
        const tid = event.payload.threadId;
        const nextTurns = event.payload.turns ?? [];
        const prevTurns = untrack(agyTurns);
        const prevPendingId = findActivePendingAgyAsk(prevTurns)?.id;
        const nextPendingId = findActivePendingAgyAsk(nextTurns)?.id;
        if ((nextTurns.length > prevTurns.length || (nextPendingId && nextPendingId !== prevPendingId)) && !untrack(splitOpen)) {
          setWorldlineHintTurn((n) => n + 1);
        }
        if (nextTurns.length > prevTurns.length && lastSentPrompt) {
          const pending = lastSentPrompt;
          const now = Date.now();
          if (pending.threadId === tid && now - pending.sentAt < 15_000) {
            const latestPrompt = nextTurns[nextTurns.length - 1]?.prompt ?? "";
            if (detectDroppedFirstChar(pending.payload, latestPrompt)) {
              const diag = pending.diagnostics;
              console.warn("[agy-first-char-dropped]", {
                threadId: tid,
                firstChar: Array.from(pending.payload.trimStart())[0] ?? "",
                sentLength: pending.payload.length,
                elapsedMs: now - pending.sentAt,
                sinceLastOutputMs: diag.lastOutputAt > 0 ? diag.now - diag.lastOutputAt : null,
                sinceLastResizeMs: diag.lastResizeAt > 0 ? diag.now - diag.lastResizeAt : null,
                sinceLastCancelMs: diag.lastCancelAt > 0 ? diag.now - diag.lastCancelAt : null,
                sinceLastControlReplyMs: diag.lastControlReplyAt > 0 ? diag.now - diag.lastControlReplyAt : null,
                isConpty: diag.isConpty,
                sendFocusMode: diag.sendFocusMode,
                bracketedPasteMode: diag.bracketedPasteMode,
              });
            }
          }
          lastSentPrompt = null;
        }
        setAgyTurns(nextTurns);
        setTurnsLoadedThreadId(tid);
        pruneOptimisticForThread(tid, nextTurns);
      },
    )
      .then((dispose) => {
        if (disposed) dispose();
        else unlistenTurns = dispose;
      })
      .catch(() => {});
    void listen<{ threadId: string; conversationId: string; swarm: AgySwarmState | null }>(
      "terminal:agy-swarm",
      (event) => {
        if (disposed || event.payload.threadId !== props.threadId) return;
        const nextSwarm = event.payload.swarm ?? null;
        setAgySwarm(nextSwarm);
        if (nextSwarm) setAgyHasSwarm(true);
      },
    )
      .then((dispose) => {
        if (disposed) dispose();
        else unlistenSwarm = dispose;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      terminalBody?.removeEventListener("keydown", onTerminalKeyDown, true);
      terminalBody?.removeEventListener("paste", onTerminalPaste, true);
      terminalBody?.removeEventListener("pointerdown", cancelAutoSend, true);
      unlistenState?.();
      unlistenTurns?.();
      unlistenSwarm?.();
    };
  });

  const startSplitResize = (e: PointerEvent) => {
    if (e.button !== 0 || !workspaceRef) return;
    e.preventDefault();
    stopSplitDrag?.();
    setDraggingSplit(true);
    setDragPreviewRatio(untrack(splitRatio));
    const onMove = (ev: PointerEvent) => {
      if (!workspaceRef) return;
      const rect = workspaceRef.getBoundingClientRect();
      if (rect.width <= 0) return;
      const next = clampAgySplitRatio((ev.clientX - rect.left) / rect.width);
      setDragPreviewRatio(next);
    };
    const cleanup = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onEnd);
      window.removeEventListener("pointercancel", onEnd);
      stopSplitDrag = undefined;
      setDraggingSplit(false);
    };
    const onEnd = () => {
      const finalRatio = untrack(dragPreviewRatio);
      cleanup();
      setDragPreviewRatio(null);
      if (finalRatio !== null) {
        setSplitRatio(finalRatio);
        saveAgySplitRatio(finalRatio);
      }
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onEnd);
    window.addEventListener("pointercancel", onEnd);
    stopSplitDrag = cleanup;
  };

  const resetSplitRatio = () => {
    setSplitRatio(DEFAULT_AGY_SPLIT_RATIO);
    saveAgySplitRatio(DEFAULT_AGY_SPLIT_RATIO);
  };

  const terminalReady = () => activeTerminalTab()?.status() === "running";

  createEffect(
    () =>
      [
        props.threadId,
        isManagedCliMode(),
        activeTerminalTab(),
        activeTerminalTab()?.status(),
        idleSessionId(),
      ] as const,
    ([, managed, tab, status, idleId]) => {
      if (!managed || !tab || status !== "running" || idleId !== tab.id) {
        return;
      }
      let cancelled = false;
      void waitForTerminalIdleSettle(tab, {
        minDelayMs: 320,
        quietMs: 180,
        maxWaitMs: 1200,
        isCancelled: () => cancelled,
      }).then((settled) => {
        if (!cancelled && settled) {
          tab.setCliReady?.(true);
          setSettledIdleSessionId(tab.id);
        }
      });
      return () => { cancelled = true; };
    },
  );

  const autoSendState = () => {
    const tab = activeTerminalTab();
    if (terminalInteracted() || tab?.error() || tab?.status() === "error" || tab?.status() === "exited") return "cancelled" as const;
    // shortcut: 除空闲信号外额外等待短暂输出静默，避开 TUI 初始化/resize 未稳态导致首字被吞。
    const readyByMode = isManagedCliMode();
    return readyByMode && tab?.status() === "running" && idleSessionId() === tab.id && settledIdleSessionId() === tab.id
      ? "ready" as const : "waiting" as const;
  };

  const resetLiveCliSessionState = (tid: string) => {
    phaseRevision++;
    clearOptimisticForThread(tid);
    setAgyPhase(null);
    setAgyLiveTaskCount(null);
    setAgyLiveSubagentCount(0);
    setAgyCoordinatorBusy(false);
    setPhaseSessionId(undefined);
    setIdleSessionId(undefined);
    setSettledIdleSessionId(undefined);
  };

  createEffect(
    () => [props.threadId, activeTerminalTab(), activeTerminalTab()?.status()] as const,
    ([tid, tab, status], prev) => {
      const sameThreadTabChanged = !!prev && prev[0] === tid && !!prev[1] && prev[1] !== tab;
      if (status === "exited" || status === "error" || sameThreadTabChanged) {
        resetLiveCliSessionState(tid);
        resetBriefSentRevision(tid);
      }
    },
  );

  const pendingOptimistic = () =>
    reconcileOptimisticTurns(agyTurns(), optimisticByThread()[props.threadId] ?? []);
  const displayedTurns = () =>
    mergeAgyTurnsWithOptimistic(agyTurns(), optimisticByThread()[props.threadId] ?? []);
  const hasPendingOptimistic = () => pendingOptimistic().length > 0;
  const hasLiveCliState = () => {
    const tab = activeTerminalTab();
    return !!tab && phaseSessionId() === tab.id;
  };
  const isActuallyRunning = () =>
    isRunningAgyPhase(agyPhase()) || !!state.running[props.threadId];
  const isCoordinatorBusy = () =>
    isActuallyRunning() &&
    (hasLiveCliState()
      ? agyCoordinatorBusy()
      : agyCoordinatorBusy() || ((agyLiveSubagentCount() ?? 0) === 0 && (agyLiveTaskCount() ?? 0) === 0));
  const isSwarmParked = () =>
    isAgySession() && isActuallyRunning() && !isCoordinatorBusy() && (agyLiveSubagentCount() ?? 0) > 0;
  const isAgyModelStarting = () =>
    isAgyMode() &&
    activeTerminalTab()?.status() === "running" &&
    agyPhase() === null &&
    !state.running[props.threadId];
  const isDevinSessionStarting = () =>
    isDevinMode() &&
    activeTerminalTab()?.status() === "running" &&
    agyPhase() === null &&
    !state.running[props.threadId];
  const isCodexSessionStarting = () =>
    isCodexMode() &&
    activeTerminalTab()?.status() === "running" &&
    agyPhase() === null &&
    !state.running[props.threadId];
  const isAgyStarting = () =>
    (isAgyMode() && (activeTerminalTab()?.status() === "starting" || isAgyModelStarting())) ||
    (isDevinMode() && (activeTerminalTab()?.status() === "starting" || isDevinSessionStarting())) ||
    (isCodexMode() && (activeTerminalTab()?.status() === "starting" || isCodexSessionStarting()));
  const canStop = () =>
    isCoordinatorBusy() ||
    isSwarmParked() ||
    ((isDevinSession() || isCodexSession()) && isActuallyRunning()) ||
    hasPendingOptimistic();
  const isComposerRunning = () => isActuallyRunning() || hasPendingOptimistic() || isTerminalPromptPendingStart(props.threadId);
  const currentQueuedPrompts = () =>
    terminalQueuedPrompts().filter((item) => item.threadId === props.threadId);
  const currentQueueHeld = () => terminalQueueHeldThreadIds().has(props.threadId);

  let lastBusyThreadId = untrack(() => props.threadId);
  createEffect(
    () => [props.threadId, isActuallyRunning() || hasPendingOptimistic() || isAgyStarting()] as const,
    ([tid, busy]) => {
      if (lastBusyThreadId && lastBusyThreadId !== tid) {
        setTerminalQueueViewBusy(lastBusyThreadId, false, { preservePendingStart: true });
      }
      lastBusyThreadId = tid;
      setTerminalQueueViewBusy(tid, busy);
    },
  );
  onCleanup(() => {
    const tid = lastBusyThreadId || untrack(() => props.threadId);
    const wasBusy = untrack(() => isActuallyRunning() || hasPendingOptimistic());
    setTerminalQueueViewBusy(tid, false, { preservePendingStart: true });
    // 切换会话卸载视图时，若仍处于刚发送未收到后端 running 的空档，交接给跨视图占位锁，
    // 避免卸载清理瞬间触发后台队列倾泻。
    if (wasBusy && !untrack(() => !!state.running[tid])) {
      markTerminalPromptDispatched(tid);
    }
  });
  const activePendingAsk = () => findActivePendingAgyAsk(displayedTurns());
  const activeAskKey = () => {
    const ask = activePendingAsk();
    return ask ? `${props.threadId}:${ask.id}` : null;
  };
  const threadScopedAskId = (scoped: string | null) => {
    const prefix = `${props.threadId}:`;
    return scoped && scoped.startsWith(prefix) ? scoped.slice(prefix.length) : null;
  };

  createEffect(
    () => [activeAskKey(), agyPhase()] as const,
    ([key, phase]) => {
      const sub = untrack(submittingAskKey);
      if (sub && (sub !== key || phase === "idle" || phase === "error")) {
        setSubmittingAskKey(null);
        if (askSubmitTimer !== undefined) {
          window.clearTimeout(askSubmitTimer);
          askSubmitTimer = undefined;
        }
      }
      const touched = untrack(touchedAskKey);
      if (touched && touched !== key) {
        setTouchedAskKey(null);
      }
    },
  );

  const sendAskSteps = async (ask: AgyAskBlock, steps: TerminalKeyStep[]) => {
    const tab = activeTerminalTab();
    const tid = props.threadId;
    const key = `${tid}:${ask.id}`;
    if (!tab || tab.status() !== "running" || agyPhase() === "idle" || agyPhase() === "error") {
      showToast(`${cliDisplayName()} 当前未处于等待回答状态`);
      return;
    }
    if (activeAskKey() !== key || submittingAskKey() === key || touchedAskKey() === key) {
      return;
    }
    setSubmittingAskKey(key);
    if (askSubmitTimer !== undefined) window.clearTimeout(askSubmitTimer);
    askSubmitTimer = window.setTimeout(() => {
      askSubmitTimer = undefined;
      if (
        untrack(submittingAskKey) === key &&
        untrack(activeAskKey) === key &&
        untrack(agyPhase) !== "idle" &&
        untrack(agyPhase) !== "error"
      ) {
        setSubmittingAskKey(null);
        showToast("未检测到 CLI 响应，请在右侧终端确认");
      }
    }, 6000);
    const ok = await sendTerminalKeySteps(tab, steps);
    if (!ok) {
      if (askSubmitTimer !== undefined) {
        window.clearTimeout(askSubmitTimer);
        askSubmitTimer = undefined;
      }
      if (untrack(submittingAskKey) === key) setSubmittingAskKey(null);
      showToast("未能写入终端，请在右侧终端回答");
    }
  };

  const sendCodexAskAction = async (
    ask: AgyAskBlock,
    action: () => Promise<void>,
  ) => {
    const tab = activeTerminalTab();
    const tid = props.threadId;
    const key = `${tid}:${ask.id}`;
    if (!tab || tab.status() !== "running" || agyPhase() === "idle" || agyPhase() === "error") {
      showToast(`${cliDisplayName()} 当前未处于等待回答状态`);
      return;
    }
    if (activeAskKey() !== key || submittingAskKey() === key || touchedAskKey() === key) {
      return;
    }
    setSubmittingAskKey(key);
    if (askSubmitTimer !== undefined) window.clearTimeout(askSubmitTimer);
    askSubmitTimer = window.setTimeout(() => {
      askSubmitTimer = undefined;
      if (
        untrack(submittingAskKey) === key &&
        untrack(activeAskKey) === key &&
        untrack(agyPhase) !== "idle" &&
        untrack(agyPhase) !== "error"
      ) {
        setSubmittingAskKey(null);
        showToast("未检测到 Codex 响应，请在右侧终端确认");
      }
    }, 6000);
    try {
      await action();
    } catch (error) {
      if (askSubmitTimer !== undefined) {
        window.clearTimeout(askSubmitTimer);
        askSubmitTimer = undefined;
      }
      if (untrack(submittingAskKey) === key) setSubmittingAskKey(null);
      showToast(`提交 Codex 回答失败：${String(error)}`);
    }
  };

  const handleSubmitAsk = (ask: AgyAskBlock, submissions: AgyAskSubmissionItem[]) =>
    isCodexSession()
      ? sendCodexAskAction(ask, () => api.submitCodexTerminalAsk(props.threadId, ask.id, submissions))
      : sendAskSteps(ask, buildAgyAskKeySteps(ask.questions, submissions));

  const handleSkipAsk = (ask: AgyAskBlock) =>
    isCodexSession()
      ? sendCodexAskAction(ask, () => api.skipCodexTerminalAsk(props.threadId, ask.id))
      : sendAskSteps(ask, buildAgyAskSkipSteps(ask.questions.length));

  const handleFocusTerminal = () => {
    activeTerminalTab()?.terminal.focus();
  };

  const waitForAgyStartupReady = async (tid: string, tab: TerminalTab): Promise<boolean> => {
    const strictReady = isAgyMode() || isCodexMode();
    const deadline = Date.now() + (strictReady ? 45_000 : 12_000);
    while (!disposedView && props.threadId === tid && activeTerminalTab() === tab && !tab.disposed) {
      if (tab.status() === "error" || tab.status() === "exited" || (tab.status() !== "running" && tab.error())) return false;
      const phase = phaseSessionId() === tab.id ? agyPhase() : null;
      if (phase === "error" && settledIdleSessionId() !== tab.id) return false;
      if (tab.status() === "running" && (settledIdleSessionId() === tab.id || isRunningAgyPhase(phase))) return true;
      // Devin 优先等待 ACP 初始化就绪；兼容无 wire 日志的旧版在超时后退回 PTY 存活判定。
      if (Date.now() >= deadline) return !strictReady && tab.status() === "running";
      await new Promise<void>((resolve) => window.setTimeout(resolve, 60));
    }
    return false;
  };

  const sendPayloadToTerminal = async (
    payload: string,
    submitMode: boolean | "steer",
    attachments?: TerminalSendAttachments,
  ): Promise<boolean> => {
    const tab = activeTerminalTab();
    if (!tab) return false;
    const tid = props.threadId;
    if (isManagedCliMode() && !await waitForAgyStartupReady(tid, tab)) return false;
    const agy = isCliSession();
    const supportsRichCli = isAgySession() || isCodexSession();
    const shouldSubmit = submitMode !== false;
    const isSteer = submitMode === "steer";
    const timestamp = Date.now();
    const realLen = untrack(() => agyTurns().length);
    const nativeImagePaths = supportsRichCli ? (attachments?.nativeImagePaths ?? []) : [];
    const extraFallbackPaths = attachments?.fallbackPaths ?? [];
    const hasAttachments = nativeImagePaths.length > 0 || extraFallbackPaths.length > 0;
    const isPromptTurn = hasAttachments || !isAgySlashUiCommand(payload);
    const isClearCmd = !hasAttachments && /^\/clear(?:\s|$)/i.test(payload.trim());
    let preparedBrief: Awaited<ReturnType<typeof prepareTerminalPromptWithDelegateBrief>> | null = null;
    let pastedImagePaths: string[] = [];
    let displayPrompt = payload;
    let outboundPayload = payload;
    const trackDrop = agy && shouldSubmit && isPromptTurn;
    let sent = false;
    try {
      if (nativeImagePaths.length > 0) {
        sent = await sendTerminalInput(tab, "", {
          submit: submitMode,
          useTerminalPaste: false,
          beforeText: async () => {
            let pasted: string[] = [];
            let failed: string[] = nativeImagePaths;
            if (api.pasteAgyTerminalImages) {
              try {
                const res = await api.pasteAgyTerminalImages(tab.id, nativeImagePaths);
                pasted = res.pastedPaths ?? [];
                failed = res.fallbackPaths ?? [];
              } catch {
                pasted = [];
                failed = nativeImagePaths;
              }
            }
            pastedImagePaths = pasted;
            if (pasted.length > 0) {
              await new Promise<void>((resolve) => window.setTimeout(resolve, 120));
            }
            displayPrompt = formatAgyPromptAfterImagePaste(
              payload,
              pasted.length,
              [...failed, ...extraFallbackPaths],
              shouldSubmit,
            );
            outboundPayload = displayPrompt;
            if (supportsRichCli && shouldSubmit && isPromptTurn && displayPrompt) {
              preparedBrief = await prepareTerminalPromptWithDelegateBrief(tid, displayPrompt);
              outboundPayload = preparedBrief.payload;
            }
            if (trackDrop && outboundPayload) {
              lastSentPrompt = {
                threadId: tid,
                payload: outboundPayload,
                sentAt: Date.now(),
                diagnostics: tab.getInputDiagnostics(),
              };
            }
            return outboundPayload;
          },
        });
      } else {
        if (supportsRichCli && shouldSubmit && isPromptTurn) {
          preparedBrief = await prepareTerminalPromptWithDelegateBrief(tid, payload);
          outboundPayload = preparedBrief.payload;
        }
        if (trackDrop) {
          lastSentPrompt = {
            threadId: tid,
            payload: outboundPayload,
            sentAt: timestamp,
            diagnostics: tab.getInputDiagnostics(),
          };
        }
        sent = await sendTerminalInput(tab, outboundPayload, {
          submit: submitMode,
          useTerminalPaste: !agy,
        });
      }
    } catch (err) {
      preparedBrief?.rollback();
      if (trackDrop && lastSentPrompt?.threadId === tid && lastSentPrompt.sentAt >= timestamp) {
        lastSentPrompt = null;
      }
      throw err;
    }
    if (!sent) {
      preparedBrief?.rollback();
      if (trackDrop && lastSentPrompt?.threadId === tid && lastSentPrompt.sentAt >= timestamp) {
        lastSentPrompt = null;
      }
    } else {
      preparedBrief?.commit();
      if (supportsRichCli && shouldSubmit && isClearCmd) {
        resetBriefSentRevision(tid);
      }
    }
    if (sent && agy && shouldSubmit && isPromptTurn) {
      if (!isSteer) {
        markTerminalPromptDispatched(tid);
      }
      if (!disposedView && props.threadId === tid && !isSteer) {
        setTerminalQueueViewBusy(tid, true);
        setOptimisticByThread((prev) => {
          const current = reconcileOptimisticTurns(untrack(agyTurns), prev[tid] ?? []);
          const last = current[current.length - 1];
          const baseTurnCount = Math.max(realLen, last ? last.baseTurnCount + 1 : 0);
          return {
            ...prev,
            [tid]: [
              ...current,
              {
                id: ++optimisticSeq,
                prompt: displayPrompt,
                images: pastedImagePaths,
                timestamp,
                baseTurnCount,
              },
            ],
          };
        });
        scheduleOptimisticStaleFallback(tid);
      }
    }
    return sent;
  };

  const handleComposerSend = (
    payload: string,
    submit: boolean,
    attachments?: TerminalSendAttachments,
  ): Promise<boolean> => {
    if (submit && isCliSession()) {
      releaseTerminalPromptQueue(props.threadId);
    }
    return sendPayloadToTerminal(payload, submit, attachments);
  };

  const isStageCommand = (rawText: string): boolean => STAGE_COMMAND_PATTERN.test(rawText);

  const isStageOnlyCommand = (rawText: string): boolean => {
    const trimmed = rawText.trim();
    const match = STAGE_COMMAND_PATTERN.exec(trimmed);
    if (!match) return false;
    const commandStart = match.index + match[1].length;
    return trimmed.slice(0, commandStart).trim().length === 0;
  };

  const handleStageSubmit = async (rawText: string, images: PromptImage[]): Promise<boolean> => {
    const trimmed = rawText.trim();
    let stage;
    try {
      stage = parseStageInput(trimmed);
    } catch (error) {
      showToast(error instanceof Error ? error.message : String(error));
      return false;
    }
    if (!stage) return false;
    if (images.length > 0) {
      showToast("/stage 暂不支持附件");
      return false;
    }
    if (stage.currentPrompt) {
      if (isComposerRunning() || isAgyStarting()) {
        enqueueTerminalPrompt(props.threadId, stage.currentPrompt, []);
      } else {
        if (!terminalReady()) {
          showToast("终端未运行，前置内容无法发送；请等待终端就绪或仅发送 /stage 指令");
          return false;
        }
        releaseTerminalPromptQueue(props.threadId);
        const accepted = await sendPayloadToTerminal(stage.currentPrompt, true);
        if (!accepted) {
          showToast("未确认写入终端，已保留草稿");
          return false;
        }
      }
    }
    try {
      await startStageThread(props.threadId, stage.stagePrompt);
      return true;
    } catch (error) {
      showToast(`创建 Stage 失败：${error instanceof Error ? error.message : String(error)}`);
      return false;
    }
  };

  const dispatchQueuedItem = async (
    item: TerminalQueuedPrompt,
    steerNow: boolean,
  ): Promise<boolean> => {
    if (item.threadId !== props.threadId) return false;
    const paths = item.images.length > 0
      ? await api.saveTerminalAttachments(item.images.map((image) => ({ ...image })))
      : [];
    if (paths.length !== item.images.length) {
      throw new Error("部分附件未能写入终端草稿");
    }
    // 仅在协调者自身运行中（或 Devin / Codex 运行中）使用引导提交；AGY 蜂群停泊或空闲时直接按 Enter 提交。
    const submitMode: boolean | "steer" =
      steerNow &&
      untrack(isCliSession) &&
      (untrack(isDevinSession) || untrack(isCodexSession) || untrack(isCoordinatorBusy))
        ? "steer"
        : true;
    if ((untrack(isAgySession) || untrack(isCodexSession)) && paths.length > 0) {
      const partitioned = partitionAgyAttachmentPaths(paths);
      if (partitioned.nativeImagePaths.length > 0) {
        return sendPayloadToTerminal(item.text.replace(/\r\n/g, "\n").trim(), submitMode, partitioned);
      }
    }
    const payload = formatTerminalPromptWithPaths(item.text, paths);
    if (!payload) return false;
    return sendPayloadToTerminal(payload, submitMode);
  };

  createEffect(
    () => props.threadId,
    (tid) => {
      if (!tid) return;
      return registerTerminalQueueDispatcher(tid, dispatchQueuedItem);
    },
  );

  const agyBackgroundTasks = createMemo(() =>
    isAgySession()
      ? deriveAgyBackgroundTasks(agyTurns(), {
          running: isComposerRunning(),
          terminalReady: terminalReady(),
          liveTaskCount: agyLiveTaskCount(),
        })
      : [],
  );

  const agySwarmDisplay = createMemo(() =>
    isAgySession()
      ? deriveAgySwarmDisplay(agySwarm(), {
          terminalReady: terminalReady(),
          liveSubagentCount: agyLiveSubagentCount(),
        })
      : null,
  );

  const handleOpenBackgroundTasks = () => {
    handleFocusTerminal();
    void sendPayloadToTerminal("/tasks", true);
  };

  const handleToggleSwarmBoard = () => {
    const tab = activeTerminalTab();
    if (!tab || tab.status() !== "running") return;
    handleFocusTerminal();
    void sendTerminalSwarmBoardToggle(tab);
  };

  const handleOpenSwarmAgents = () => {
    handleFocusTerminal();
    void sendPayloadToTerminal("/agents", true);
  };

  const handleStopParkedSwarm = async (tab: TerminalTab) => {
    if (stoppingSwarm) return;
    stoppingSwarm = true;
    const tid = props.threadId;
    const activeCount = untrack(agyLiveSubagentCount) ?? untrack(agySwarmDisplay)?.activeWorkers ?? 0;
    try {
      const ok = await confirm(
        activeCount > 0
          ? `当前有 ${activeCount} 个蜂群成员正在后台执行，Esc 无法中止后台成员。\n\n将重启当前反重力 CLI 并自动恢复会话（保留全部对话记录与看板，同时中止所有后台成员）。\n\n如需单独终止某个成员，可取消后点击「管理」在 /agents 中按 K。`
          : "将重启当前反重力 CLI 并自动恢复会话，以中止后台执行的蜂群成员（保留全部对话记录与看板）。",
        {
          title: "停止蜂群协作",
          kind: "warning",
          okLabel: "停止并恢复会话",
          cancelLabel: "取消",
        },
      );
      if (!ok || disposedView || untrack(() => props.threadId) !== tid) return;
      holdTerminalPromptQueue(tid);
      resetLiveCliSessionState(tid);
      resetBriefSentRevision(tid);
      const group = getTerminalGroup(`thread:${tid}`);
      const targetCwd = tab.cwd || untrack(cwd);
      const opts = {
        initCommand: untrack(initCommand),
        fontSize: state.settings?.terminalFontSize ?? 13,
        altScreen: untrack(isAgySession) || untrack(isCodexSession),
        allowResume: true,
      };
      await closeTerminalTab(group, tab);
      if (!disposedView && untrack(() => props.threadId) === tid && group.tabs().length === 0) {
        createTerminalTab(group, tid, targetCwd, opts);
      }
    } catch (error) {
      if (!disposedView) showToast(`停止蜂群失败：${error}`);
    } finally {
      stoppingSwarm = false;
    }
  };

  const handleStop = () => {
    const tab = activeTerminalTab();
    if (!tab) return;
    if (untrack(isSwarmParked)) {
      void handleStopParkedSwarm(tab);
      return;
    }
    holdTerminalPromptQueue(props.threadId);
    if (sendTerminalCancel(tab) && !isRunningAgyPhase(untrack(agyPhase))) {
      clearOptimisticForThread(props.threadId);
    }
  };

  const agentState = (): { label: string; tone: TerminalAgentTone } | undefined => {
    const phase = agyPhase();
    if (!isManagedCliMode() && phase === null) return undefined;
    const subagents = agyLiveSubagentCount() ?? 0;
    const swarmMode = agyHasSwarm() || !!agySwarmDisplay();
    if (isRunningAgyPhase(phase) && phase !== "reviewing" && subagents > 0) {
      if (swarmMode) {
        return {
          label: agyCoordinatorBusy() ? `蜂群协调 (${subagents})` : `蜂群协作 (${subagents})`,
          tone: "running",
        };
      }
      return { label: `子代理 (${subagents})`, tone: "running" };
    }
    switch (phase) {
      case "working":
        return { label: "执行中", tone: "running" };
      case "tool_use":
        return { label: "调用工具中", tone: "running" };
      case "reviewing":
        return { label: "等待确认", tone: "waiting" };
      case "error":
        return { label: "执行出错", tone: "error" };
      case "idle":
        return completedOnce()
          ? { label: "已完成", tone: "done" }
          : { label: "空闲", tone: "idle" };
      default:
        return isAgyModelStarting()
          ? { label: "加载模型中…", tone: "waiting" }
          : isDevinSessionStarting() || isCodexSessionStarting()
            ? { label: "启动中…", tone: "waiting" }
            : { label: "空闲", tone: "idle" };
    }
  };

  const toggleStar = async () => {
    const meta = currentMeta();
    if (!meta || starUpdating()) return;
    const starred = !meta.starred;
    setStarUpdating(true);
    setState(s => {
      const thread = s.threads.find((item) => item.id === meta.id);
      if (thread) thread.starred = starred;
    });
    try {
      await api.setThreadStarred(meta.id, starred);
      void refreshThreads();
    } catch (error) {
      setState(s => {
        const thread = s.threads.find((item) => item.id === meta.id);
        if (thread) thread.starred = !starred;
      });
      void message(String(error), { kind: "error" });
    } finally {
      setStarUpdating(false);
    }
  };

  let resumingCli = false;
  const resumeCliSession = async () => {
    if (resumingCli || !isCliSession()) return;
    const tid = props.threadId;
    const tab = activeTerminalTab();
    resumingCli = true;
    try {
      holdTerminalPromptQueue(tid);
      resetLiveCliSessionState(tid);
      resetBriefSentRevision(tid);
      const group = getTerminalGroup(`thread:${tid}`);
      const targetCwd = tab?.cwd || untrack(cwd);
      const opts = {
        initCommand: untrack(initCommand),
        fontSize: state.settings?.terminalFontSize ?? 13,
        altScreen: untrack(isAgySession) || untrack(isCodexSession),
        allowResume: true,
      };
      if (tab) {
        await closeTerminalTab(group, tab);
      }
      if (!disposedView && untrack(() => props.threadId) === tid && group.tabs().length === 0) {
        createTerminalTab(group, tid, targetCwd, opts);
      }
      showToast(`正在恢复 ${cliDisplayName()} 会话…`);
    } catch (error) {
      if (!disposedView) showToast(`恢复 CLI 会话失败：${String(error)}`);
    } finally {
      resumingCli = false;
    }
  };

  // 向标签栏与活动面板上报当前终端 CLI 运行阶段（运行/等待确认/错误/子代理与世界线数）。
  createEffect(
    () => {
      const tid = props.threadId;
      const phase = agyPhase() ?? null;
      const subagents = agyLiveSubagentCount() ?? 0;
      const hasSwarm = agyHasSwarm();
      const coordinatorBusy = agyCoordinatorBusy();
      const turns = displayedTurns();
      const waitingAsk = phase === "reviewing" || turns.some((t) => t.asks?.some((a) => a.status === "pending"));
      const modelLabel = isAgySession()
        ? (agyLiveModelLabel() || agyModelLabel())
        : isDevinSession()
          ? (agyLiveModelLabel() || devinModelLabel())
          : isCodexSession()
            ? (agyLiveModelLabel() || codexModelLabel())
            : null;
      return {
        tid,
        info: {
          phase,
          subagents,
          hasSwarm,
          coordinatorBusy,
          waitingAsk,
          error: phase === "error",
          worldlineCount: turns.length,
          modelLabel,
        },
      };
    },
    ({ tid, info }) => {
      reportThreadCliLive(tid, info);
    },
  );

  // 向左侧当前会话卡片与标签右键菜单注册终端会话专属操作。
  createEffect(
    () => {
      const tid = props.threadId;
      const cli = isCliSession();
      const wlOpen = splitOpen();
      const wlCount = displayedTurns().length;
      const cliName = cliDisplayName();
      const modelLabel = isAgySession()
        ? (agyLiveModelLabel() || agyModelLabel())
        : isDevinSession()
          ? (agyLiveModelLabel() || devinModelLabel())
          : isCodexSession()
            ? (agyLiveModelLabel() || codexModelLabel())
            : "";
      return { tid, cli, wlOpen, wlCount, cliName, modelLabel };
    },
    ({ tid, cli, wlOpen, wlCount, cliName, modelLabel }) => {
      registerCurrentSessionActions({
        threadId: tid,
        kind: "terminal",
        cliLabel: cli ? cliName : "终端",
        modelLabel,
        worldlineCount: wlCount,
        worldlineOpen: wlOpen,
        canWorldline: cli,
        toggleWorldline: () => setSplitOpen((open) => !open),
        canResumeCli: cli,
        resumeCliSession: () => { void resumeCliSession(); },
        stopTask: handleStop,
        toggleStar: () => { void toggleStar(); },
      });
    },
  );
  onCleanup(() => {
    unregisterCurrentSessionActions(props.threadId);
  });

  return (
    <main class="chat terminal-session-view">
      <div class="chat-shell">
        <div ref={workspaceRef} class={["terminal-agy-workspace", { "split-open": showWorldline() }]}>
          <Show when={showComposer()}>
            <section
              class="terminal-agy-pane"
              style={{ width: showWorldline() ? `${(splitRatio() * 100).toFixed(2)}%` : undefined }}
              aria-label={showWorldline() ? `${cliDisplayName()} 对话式世界线` : undefined}
            >
              <Show when={showWorldline()}>
                <TerminalAgyConversation
                  threadId={props.threadId}
                  turns={displayedTurns()}
                  cliLabel={cliDisplayName()}
                  allowInteractiveAsk={isAgySession() || isCodexSession()}
                  agyPhase={agyPhase()}
                  subagentCount={agyLiveSubagentCount() ?? 0}
                  coordinatorBusy={isCoordinatorBusy()}
                  hasSwarm={agyHasSwarm() || !!agySwarmDisplay()}
                  swarmParked={isSwarmParked()}
                  hasConversationId={!!cliConversationId()}
                  hasPendingOptimistic={hasPendingOptimistic()}
                  activeAskId={activePendingAsk()?.id ?? null}
                  submittingAskId={threadScopedAskId(submittingAskKey())}
                  touchedAskId={threadScopedAskId(touchedAskKey())}
                  terminalReady={terminalReady()}
                  onSubmitAsk={handleSubmitAsk}
                  onSkipAsk={handleSkipAsk}
                  onFocusTerminal={handleFocusTerminal}
                  onToggleSwarmBoard={isAgySession() && (agyHasSwarm() || !!agySwarmDisplay()) ? handleToggleSwarmBoard : undefined}
                  onManageSwarmAgents={isAgySession() && (agyHasSwarm() || !!agySwarmDisplay()) ? handleOpenSwarmAgents : undefined}
                  onStop={canStop() ? handleStop : undefined}
                  stopTitle={isDevinSession() ? "停止当前任务（向 Devin CLI 发送两次 Esc）" : undefined}
                  onCollapse={() => setSplitOpen(false)}
                  onHandle={bindConvHandle}
                />
              </Show>
              <div class={["terminal-composer-dock", { "is-agy": isCliSession() }]}>
                <TerminalComposer
                  threadId={props.threadId}
                  topSlot={
                    <Show when={isAgySession() || isCodexSession()}>
                      <SessionDelegateBar threadId={props.threadId} compact />
                    </Show>
                  }
                  barSlot={
                    <>
                      <Show when={isAgySession()}>
                        <TerminalAgyHandoffPicker
                          threadId={props.threadId}
                          currentAccountId={agyAccountId()}
                          model={agyModel()}
                        />
                        <AntigravityQuotaBadge model={agyModel()} accountId={agyAccountId()} />
                      </Show>
                      <Show when={isCodexSession()}>
                        <TerminalCodexHandoffPicker
                          threadId={props.threadId}
                          currentAccountId={codexAccountId()}
                        />
                        <CodexQuotaBadge accountId={codexAccountId()} />
                      </Show>
                      <Show when={isCliSession()}>
                        <button
                          type="button"
                          class={["terminal-composer-attach", "terminal-worldline-toggle", { active: splitOpen() }]}
                          title={splitOpen() ? "收起世界线分屏" : "展开世界线分屏（查看用户输入与 AI 最终结论）"}
                          aria-expanded={splitOpen() ? "true" : "false"}
                          onClick={() => setSplitOpen((open) => !open)}
                        >
                          <span class="chat-action-chevron" aria-hidden="true">
                            <IconStopwatch size={13} />
                            <Show keyed when={!splitOpen() && worldlineHintTurn()}>
                              <span class="repo-time-toggle-hand" />
                            </Show>
                          </span>
                          <span>世界线</span>
                          <Show when={displayedTurns().length > 0}>
                            <span class="terminal-worldline-count">{displayedTurns().length}</span>
                          </Show>
                        </button>
                      </Show>
                    </>
                  }
                  agy={isCliSession()}
                  nativeImagePaste={isAgySession() || isCodexSession()}
                  cliLabel={cliDisplayName()}
                  autoFocus={showWorldline()}
                  autoSendState={autoSendState()}
                  starting={isAgyStarting()}
                  terminalReady={terminalReady()}
                  waitingAsk={!!activePendingAsk() && agyPhase() !== "idle" && agyPhase() !== "error"}
                  running={isComposerRunning()}
                  supportsSteer={
                    isActuallyRunning() &&
                    agyPhase() !== "reviewing" &&
                    (isDevinSession() || isAgySession() || isCodexSession())
                  }
                  steerKeyLabel={
                    isDevinSession() || isCodexSession() || !isCoordinatorBusy() ? "Enter" : "Alt+M"
                  }
                  stopTitle={isDevinSession() ? "停止当前任务（向 Devin CLI 发送两次 Esc）" : undefined}
                  swarmParked={isSwarmParked()}
                  swarm={agySwarmDisplay()}
                  onToggleSwarmBoard={isAgySession() ? handleToggleSwarmBoard : undefined}
                  onManageSwarmAgents={isAgySession() ? handleOpenSwarmAgents : undefined}
                  backgroundTasks={agyBackgroundTasks()}
                  onOpenTasks={isAgySession() ? handleOpenBackgroundTasks : undefined}
                  queuedItems={currentQueuedPrompts()}
                  queueHeld={currentQueueHeld()}
                  dispatchingQueueIds={terminalQueueDispatchingIds()}
                  failedQueueIds={terminalQueueFailedIds()}
                  canStop={canStop()}
                  onStop={handleStop}
                  onSend={handleComposerSend}
                  isStageCommand={isCliSession() ? isStageCommand : undefined}
                  isStageOnlyCommand={isCliSession() ? isStageOnlyCommand : undefined}
                  onStageSubmit={isCliSession() ? handleStageSubmit : undefined}
                  onEnqueue={(text, images) => enqueueTerminalPrompt(props.threadId, text, images)}
                  onWithdrawQueued={(item) => removeTerminalQueuedPrompt(item.id)}
                  onSendQueuedNow={(item, steerNow) => {
                    void dispatchTerminalQueuedPrompt(item, steerNow);
                  }}
                />
              </div>
            </section>
          </Show>
          <Show when={showWorldline()}>
            <div
              class={["terminal-split-resizer", { dragging: draggingSplit() }]}
              role="separator"
              aria-orientation="vertical"
              aria-label="调整 CLI 与世界线分屏比例"
              title="拖拽调整分屏宽度，双击恢复 2:1"
              onPointerDown={startSplitResize}
              onDblClick={resetSplitRatio}
            />
            <Show when={dragPreviewRatio() !== null}>
              <div
                class="terminal-split-guide"
                style={{ left: `${(dragPreviewRatio()! * 100).toFixed(2)}%` }}
                aria-hidden="true"
              />
            </Show>
          </Show>
          <div ref={terminalBodyRef} class="terminal-session-body">
            <WorkspaceTerminal
              threadId={props.threadId}
              cwd={cwd()}
              initCommand={initCommand()}
              altScreen={isAgySession() || isCodexSession()}
              autoFocus={!showWorldline()}
              statusSummary={
                isAgyMode()
                  ? agyStatusSummary()
                  : isDevinMode()
                    ? devinStatusSummary()
                    : isCodexMode()
                      ? codexStatusSummary()
                      : undefined
              }
              agentStateLabel={agentState()?.label}
              agentStateTone={agentState()?.tone}
              fontSize={state.settings?.terminalFontSize ?? 13}
            />
          </div>
        </div>
        <StageRail threadId={props.threadId} />
      </div>
    </main>
  );
}
