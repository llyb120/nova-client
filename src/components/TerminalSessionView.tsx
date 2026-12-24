import { isMobileViewport } from "../responsive";
import { useMobileDismiss } from "../starlink/mobileHistory";
import { FateHeader } from "./ThemeScenes";
import { listen } from "@tauri-apps/api/event";
import { confirm, message } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, For, Loading, onCleanup, onSettled, Show, untrack } from "solid-js";
import {
  buildAgyAskKeySteps,
  buildAgyAskSkipSteps,
  deriveAgyBackgroundTasks,
  deriveAgySwarmDisplay,
  detectDroppedFirstChar,
  findActivePendingAgyAsk,
  formatAgyPromptAfterImagePaste,
  formatTerminalPromptWithPaths,
  isAgySlashUiCommand,
  mergeAgyTurnsWithOptimistic,
  partitionAgyAttachmentPaths,
  reconcileOptimisticTurns,
  type AgyAskSubmissionItem,
  type OptimisticAgyTurn,
  type TerminalKeyStep,
  type TerminalSendAttachments,
} from "../agyTerminalPrompt";
import { cliTurnsToGroups, partitionCliTurnAsks } from "../cliTurnsAdapter";
import { api } from "../ipc";
import {
  prepareTerminalPromptWithDelegateBrief,
  resetBriefSentRevision,
} from "../orchestrator";
import { promptDisplayOf, rememberPromptDisplay } from "../promptDisplay";
import { hasTerminalDraft } from "../promptDraft";
import { resolveUserScrollStick } from "../scrollStick";
import {
  ensureModelOptions,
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
  switchAgyModel,
  switchingAgyModel,
  terminalQueueDispatchingIds,
  terminalQueueFailedIds,
  terminalQueueHeldThreadIds,
  terminalQueuedPrompts,
  type TerminalQueuedPrompt,
} from "../terminalPromptQueue";
import {
  closeTerminalTab,
  createTerminalTab,
  ensureTerminalTabStarted,
  getTerminalGroup,
  registerTerminalReclaimGuard,
  retryMirroredTerminal,
  sendTerminalCancel,
  sendTerminalInput,
  sendTerminalKeySteps,
  sendTerminalSwarmBoardToggle,
  waitForTerminalIdleSettle,
  type TerminalTab,
} from "../terminalSessions";
import { isFateTheme, isSteinsTheme } from "../themes";
import type { AgyAskBlock, AgySwarmState, AgyTurn, PromptImage } from "../types";
import { terminalCliLabel } from "../utils";
import { agyModelFromLabel } from "../agyModel";
import { setWorkspaceLayout, workspaceLayout } from "../workspaceLayout";
import { AntigravityQuotaBadge } from "./AntigravityQuotaBadge";
import { SearchSelect } from "./SearchSelect";
import { CodexQuotaBadge } from "./CodexQuotaBadge";
import { HtmlTranscript, type HtmlTranscriptHandle } from "./HtmlTranscript";
import { SessionDelegateBar } from "./SessionDelegateBar";
import { SteinsChatHeader } from "./SteinsHome";
import { TerminalAgyAskCard } from "./TerminalAgyAskCard";
import { TerminalAgyHandoffPicker } from "./TerminalAgyHandoffPicker";
import { TerminalCodexHandoffPicker } from "./TerminalCodexHandoffPicker";
import {
  isRunningAgyPhase,
  type AgyAgentPhase,
} from "./TerminalAgyConversation";
import { TerminalComposer } from "./TerminalComposer";
import {
  loadThreadPipState,
  saveThreadPipState,
  TerminalPipOverlay,
  type TerminalPipMode,
} from "./TerminalPipOverlay";
import {
  registerCurrentSessionActions,
  reportThreadCliLive,
  unregisterCurrentSessionActions,
} from "../sessionTabsStore";
import "./HtmlTurn.css";
import {
  holdStarlinkResumeSync,
  isStarlinkActive,
  isStarlinkQueueDispatchReady,
  onStarlinkForegroundResumed,
  onStarlinkReconnected,
} from "../starlink/bridge";
import { isWebStarlinkMode } from "../starlink/env";
import { hostWindowTarget } from "../starlink/windowTabs";
import { setTerminalCliPhase } from "../terminalCliState";
import WorkspaceTerminal, { confirmRemoteStart, RemoteTerminalNotice, type TerminalAgentTone } from "./WorkspaceTerminal";
import { IconTerminal } from "./icons";


export default function TerminalSessionView(props: { threadId: string; focused?: boolean }) {
  const isFocused = () => props.focused !== false;
  const currentMeta = () => state.threads.find((thread) => thread.id === props.threadId);
  const cwd = () => currentMeta()?.worktree?.path || currentMeta()?.cwd || (state.currentId === props.threadId ? state.cwd : "") || "";
  const cwdDisplay = () => currentMeta()?.worktree?.repo || cwd();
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
  // 受管 CLI 记住每个会话的画中画状态（含最小化与最小化前的展开形态），切换会话或重开后保持不丢。
  const initialPipState = loadThreadPipState(untrack(() => props.threadId));
  const [pipMode, setPipModeState] = createSignal<TerminalPipMode>(initialPipState.mode);
  const [pipRestoreMode, setPipRestoreMode] = createSignal<"pip" | "expanded">(initialPipState.restoreMode);
  createEffect(
    () => props.threadId,
    (tid, prev) => {
      if (!tid || prev === undefined || tid === prev) return;
      const saved = loadThreadPipState(tid);
      setPipModeState(saved.mode);
      setPipRestoreMode(saved.restoreMode);
    },
  );
  const setPipMode = (next: TerminalPipMode | ((prev: TerminalPipMode) => TerminalPipMode)) => {
    const tid = untrack(() => props.threadId);
    setPipModeState((prev) => {
      const resolved = typeof next === "function" ? next(prev) : next;
      let nextRestore = untrack(pipRestoreMode);
      if (resolved === "minimized" && (prev === "pip" || prev === "expanded")) {
        nextRestore = prev;
        setPipRestoreMode(prev);
      } else if (resolved === "pip" || resolved === "expanded") {
        nextRestore = resolved;
        setPipRestoreMode(resolved);
      }
      saveThreadPipState(tid, resolved, nextRestore);
      return resolved;
    });
  };
  const [agyTurns, setAgyTurns] = createSignal<AgyTurn[]>([]);
  const [turnsLoadedThreadId, setTurnsLoadedThreadId] = createSignal<string | null>(null);
  let transcriptRef: HtmlTranscriptHandle | undefined;
  const [transcriptReady, setTranscriptReady] = createSignal(false);
  const [stickToBottom, setStickToBottom] = createSignal(true);
  let lastScrollTop = 0;
  let scrollQueued = false;
  const [optimisticByThread, setOptimisticByThread] = createSignal<Record<string, OptimisticAgyTurn[]>>({});
  const [restoredDraft, setRestoredDraft] = createSignal<{ seq: number; threadId: string; text: string } | null>(null);
  const [submittingAskKey, setSubmittingAskKey] = createSignal<string | null>(null);
  const [touchedAskKey, setTouchedAskKey] = createSignal<string | null>(null);
  let pipHostRef: HTMLDivElement | undefined;
  let chatBodyRef: HTMLDivElement | undefined;
  let terminalBodyRef: HTMLDivElement | undefined;
  let detachTerminalBodyListeners: (() => void) | undefined;
  let turnRequestSeq = 0;
  let swarmRequestSeq = 0;
  let optimisticSeq = 0;
  let restoredDraftSeq = 0;
  let optimisticPruneTimer: number | undefined;
  let optimisticStaleTimer: number | undefined;
  let askSubmitTimer: number | undefined;
  let lastSentPrompt: {
    threadId: string;
    payload: string;
    sentAt: number;
    diagnostics: ReturnType<TerminalTab["getInputDiagnostics"]>;
  } | null = null;

  const cancelBottomFollow = () => setStickToBottom(false);
  const pinBottom = () => {
    if (!stickToBottom()) return;
    transcriptRef?.scrollToBottom();
    lastScrollTop = transcriptRef?.scrollTop() ?? 0;
  };
  const scheduleBottomPin = () => {
    if (scrollQueued) return;
    scrollQueued = true;
    queueMicrotask(() => {
      scrollQueued = false;
      pinBottom();
    });
  };
  const enableBottomFollow = () => {
    setStickToBottom(true);
    scheduleBottomPin();
  };

  const bindTerminalBodyRef = (el: HTMLDivElement | undefined) => {
    if (terminalBodyRef === el) return;
    detachTerminalBodyListeners?.();
    detachTerminalBodyListeners = undefined;
    terminalBodyRef = el;
    if (!el) return;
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
    el.addEventListener("keydown", onTerminalKeyDown, true);
    el.addEventListener("paste", onTerminalPaste, true);
    el.addEventListener("pointerdown", cancelAutoSend, true);
    detachTerminalBodyListeners = () => {
      el.removeEventListener("keydown", onTerminalKeyDown, true);
      el.removeEventListener("paste", onTerminalPaste, true);
      el.removeEventListener("pointerdown", cancelAutoSend, true);
    };
  };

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
      if (isRunningAgyPhase(untrack(agyPhase)) || untrack(() => !!state.running[tid])) return;
      // Web Starlink 切后台或正在重连/探活/对账时，绝不因定时到期误清乐观态而提前放行队列。
      if (
        !untrack(isStarlinkQueueDispatchReady) ||
        (isWebStarlinkMode() && typeof document !== "undefined" && document.visibilityState === "hidden")
      ) {
        return;
      }
      const pending = reconcileOptimisticTurns(
        untrack(agyTurns),
        untrack(optimisticByThread)[tid] ?? [],
      );
      if (pending.length === 0) return;
      const tab = untrack(activeTerminalTab);
      void (async () => {
        // 先向后端复核最新轮次与运行态，避免仅因 Starlink 事件延迟而误判未发出去。
        const [freshTurns, freshState] = await Promise.all([
          api.getAgyTerminalTurns(tid).catch(() => null),
          tab && tab.status() === "running"
            ? api.getTerminalCliState(tid, tab.id).catch(() => null)
            : Promise.resolve(null),
        ]);
        if (disposedView || untrack(() => props.threadId) !== tid) return;
        // 两次远端查询均失败（如连接刚中断）时无法确认目标机状态：保留乐观占位，绝不误判空闲。
        if (freshTurns === null && freshState === null) {
          return;
        }
        if (freshTurns) {
          setAgyTurns(freshTurns);
          setTurnsLoadedThreadId(tid);
          pruneOptimisticForThread(tid, freshTurns);
        }
        const livePhase = freshState?.phase;
        if (
          livePhase === "working" ||
          livePhase === "tool_use" ||
          livePhase === "reviewing"
        ) {
          setTerminalCliPhase(tid, livePhase);
          setPhaseSessionId(tab?.id);
          setAgyPhase(livePhase);
          clearOptimisticTimers();
          return;
        }
        if (isRunningAgyPhase(untrack(agyPhase)) || untrack(() => !!state.running[tid])) return;
        const remaining = reconcileOptimisticTurns(
          untrack(agyTurns),
          untrack(optimisticByThread)[tid] ?? [],
        );
        if (remaining.length === 0) return;
        const dropped = remaining[remaining.length - 1];
        clearOptimisticForThread(tid);
        const restoreText = dropped?.prompt?.trim() ?? "";
        if (restoreText) {
          setRestoredDraft({ seq: ++restoredDraftSeq, threadId: tid, text: restoreText });
          showToast("未检测到终端开始执行，消息已退回输入框，请打开终端确认后重发");
        } else {
          showToast("未检测到终端开始执行，请打开终端确认消息是否已提交");
        }
      })();
    }, delayMs);
  };

  const activeTerminalTab = () => getTerminalGroup(`thread:${props.threadId}`).tabs()[0];

  // An exited mirror can be cached while the desktop starts a new PTY.
  const cached = untrack(activeTerminalTab);
  if (cached && untrack(cached.mirrorState)) retryMirroredTerminal(cached);
  const disconnected = () => activeTerminalTab()?.mirrorState() && activeTerminalTab();
  const [startingSavedCli, setStartingSavedCli] = createSignal(false);
  const showTerminal = () => !disconnected() && !startingSavedCli();
  useMobileDismiss(() => isFocused() && isCliSession() && showTerminal() && pipMode() === "expanded",
    () => setPipMode("pip"), "content");

  const syncCliPhaseFromBackend = (tid: string, tab: TerminalTab | undefined, isCancelled?: () => boolean): Promise<void> => {
    if (!tab || tab.status() !== "running") return Promise.resolve();
    const revision = phaseRevision;
    return api.getTerminalCliState(tid, tab.id)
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
          setTerminalCliPhase(tid, phase);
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
    detachTerminalBodyListeners?.();
    detachTerminalBodyListeners = undefined;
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
      setSettledIdleSessionId(undefined);
      setTerminalInteracted(false);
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

  const refreshCliTurns = (tid: string, opts?: { silent?: boolean }): Promise<void> => {
    if (!opts?.silent) {
      setTurnsLoadedThreadId((prev) => (prev === tid ? prev : null));
    }
    const seq = ++turnRequestSeq;
    return api.getAgyTerminalTurns(tid)
      .then((turns) => {
        if (disposedView || seq !== turnRequestSeq || untrack(() => props.threadId) !== tid) return;
        setAgyTurns(turns);
        setTurnsLoadedThreadId(tid);
        pruneOptimisticForThread(tid, turns);
      })
      .catch(() => {
        if (disposedView || seq !== turnRequestSeq || untrack(() => props.threadId) !== tid) return;
        if (!opts?.silent) {
          setAgyTurns([]);
          setTurnsLoadedThreadId(tid);
        }
      });
  };

  const refreshCliSwarm = (tid: string, opts?: { silent?: boolean }) => {
    const seq = ++swarmRequestSeq;
    void api.getAgyTerminalSwarm(tid)
      .then((swarm) => {
        if (disposedView || seq !== swarmRequestSeq || untrack(() => props.threadId) !== tid) return;
        setAgySwarm(swarm ?? null);
        if (swarm) setAgyHasSwarm(true);
      })
      .catch(() => {
        if (disposedView || seq !== swarmRequestSeq || untrack(() => props.threadId) !== tid) return;
        if (!opts?.silent) {
          setAgySwarm(null);
        }
      });
  };

  const refreshLiveCliSnapshot = (syncThreads: boolean): Promise<void> => {
    if (disposedView) return Promise.resolve();
    const tid = untrack(() => props.threadId);
    if (!tid || !untrack(isCliSession)) return Promise.resolve();
    const tasks: Promise<unknown>[] = [
      refreshCliTurns(tid, { silent: true }),
      syncCliPhaseFromBackend(tid, untrack(activeTerminalTab)),
    ];
    if (untrack(isAgySession)) {
      refreshCliSwarm(tid, { silent: true });
    }
    if (syncThreads) {
      tasks.push(refreshThreads().catch(() => {}));
    }
    return Promise.allSettled(tasks).then(() => {});
  };

  let turnsThreadId = untrack(() => props.threadId);
  createEffect(
    () => [props.threadId, cliConversationId(), isCliSession()] as const,
    ([tid, , cli]) => {
      const switched = tid !== turnsThreadId;
      turnsThreadId = tid;
      if (!cli) {
        setAgyTurns([]);
        setTurnsLoadedThreadId(null);
        return;
      }
      if (switched) setAgyTurns([]);
      refreshCliTurns(tid);
    },
  );

  createEffect(
    () => [props.threadId, cliConversationId(), isAgySession()] as const,
    ([tid, , agy]) => {
      if (!agy) {
        setAgySwarm(null);
        return;
      }
      refreshCliSwarm(tid);
    },
  );

  // 会话搜索点击命中：待目标 CLI 会话轮次加载完成后滚动并高亮命中内容。
  createEffect(
    () => {
      const hit = searchReveal();
      if (!hit || hit.threadId !== props.threadId || !isCliSession()) return null;
      return {
        hit,
        ready: transcriptReady(),
        loaded: turnsLoadedThreadId() === props.threadId,
      };
    },
    (target) => {
      if (!target || !target.ready || !target.loaded) return;
      const handle = transcriptRef;
      if (!handle) return;
      setSearchReveal(null);
      cancelBottomFollow();
      const { hit } = target;
      queueMicrotask(() => {
        if (props.threadId === hit.threadId && handle === transcriptRef) {
          handle.revealMatch(hit.itemId, hit.query);
        }
      });
    },
  );

  onSettled(() => {
    let disposed = false;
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
          if (next === "reviewing" && prev !== "reviewing") {
            void refreshCliTurns(tid, { silent: true });
          }
        } else if (next === "idle" && isRunningAgyPhase(prev)) {
          setCompletedOnce(true);
          void refreshCliTurns(tid, { silent: true });
          if (untrack(isAgySession)) {
            void refreshAntigravityQuota(false, untrack(agyAccountId));
          } else if (untrack(isCodexSession)) {
            void refreshCodexQuota(false, untrack(codexAccountId));
          }
          scheduleOptimisticPrune(tid);
        } else if (next === "error") {
          setCompletedOnce(false);
          if (prev !== "error") {
            void refreshCliTurns(tid, { silent: true });
          }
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
    const offReconnect = onStarlinkReconnected(() => {
      if (disposed) return;
      const work = refreshLiveCliSnapshot(false);
      holdStarlinkResumeSync(work);
      return work;
    });
    const offForegroundResumed = onStarlinkForegroundResumed(() => {
      if (disposed) return;
      const work = refreshLiveCliSnapshot(false);
      holdStarlinkResumeSync(work);
      return work;
    });
    let wasHidden = false;
    let lastResumeRefreshAt = 0;
    const triggerForegroundRefresh = () => {
      // Web Starlink 切回前台统一由 webClient 探活后经 onStarlinkForegroundResumed / onStarlinkReconnected 触发，
      // 避免抢在半开连接检测完成前发远端快照请求。
      if (isWebStarlinkMode()) return;
      const now = Date.now();
      if (now - lastResumeRefreshAt < 400) return;
      lastResumeRefreshAt = now;
      if (isStarlinkActive()) void refreshLiveCliSnapshot(true);
    };
    const onVisibilityChange = () => {
      if (disposed) return;
      if (document.visibilityState === "hidden") {
        wasHidden = true;
      } else if (document.visibilityState === "visible" && wasHidden) {
        wasHidden = false;
        triggerForegroundRefresh();
      }
    };
    const onPageHide = () => {
      wasHidden = true;
    };
    const onPageShow = (event: PageTransitionEvent) => {
      if (disposed) return;
      if (event.persisted || wasHidden) {
        wasHidden = false;
        triggerForegroundRefresh();
      }
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    window.addEventListener("pagehide", onPageHide);
    window.addEventListener("pageshow", onPageShow);
    return () => {
      disposed = true;
      offReconnect();
      offForegroundResumed();
      document.removeEventListener("visibilitychange", onVisibilityChange);
      window.removeEventListener("pagehide", onPageHide);
      window.removeEventListener("pageshow", onPageShow);
      unlistenState?.();
      unlistenTurns?.();
      unlistenSwarm?.();
    };
  });

  // 键盘滚动仅响应聚焦分屏，与普通聊天页一致；终端放大态时让位给终端原生按键。
  onSettled(() => {
    const scrollUpKeys = new Set(["ArrowUp", "PageUp", "Home"]);
    const scrollDownKeys = new Set(["ArrowDown", "PageDown", "End"]);
    const handleScrollKey = (event: KeyboardEvent) => {
      if (!isCliSession() || !isFocused() || pipMode() === "expanded") return;
      const scrollsUp = scrollUpKeys.has(event.key) || (event.key === " " && event.shiftKey);
      const scrollsDown = scrollDownKeys.has(event.key) || (event.key === " " && !event.shiftKey);
      if (event.altKey || event.ctrlKey || event.metaKey) return;
      if (!scrollsUp && !scrollsDown) return;
      if (transcriptRef?.hasFocusedInput()) return;
      event.preventDefault();
      transcriptRef?.scrollBy(scrollsDown ? 100 : -100);
      if (scrollsDown && (transcriptRef?.isAtBottom() ?? true) && !stickToBottom()) enableBottomFollow();
      else if (!(transcriptRef?.isAtBottom() ?? true)) cancelBottomFollow();
    };
    window.addEventListener("keydown", handleScrollKey, true);
    return () => window.removeEventListener("keydown", handleScrollKey, true);
  });

  const terminalReady = () => activeTerminalTab()?.status() === "running";
  const composerReady = () => terminalReady() && !switchingAgyModel(props.threadId);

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
    if ((tab?.mirror && !tab.allowInitialAutoSend) || terminalInteracted() || tab?.error() || tab?.status() === "error" || tab?.status() === "exited") return "cancelled" as const;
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
  let lastActuallyRunning = untrack(isActuallyRunning);
  createEffect(
    () => [props.threadId, isActuallyRunning(), isActuallyRunning() || hasPendingOptimistic() || isAgyStarting()] as const,
    ([tid, actuallyRunning, busy]) => {
      if (lastBusyThreadId && lastBusyThreadId !== tid) {
        setTerminalQueueViewBusy(lastBusyThreadId, false, { preservePendingStart: true });
        lastActuallyRunning = false;
      }
      // 仅当真实运行态从 true 回落到 false 时才允许连带清掉 pendingStart；
      // 乐观消息刚被 agyTurns 折叠、而 agyPhase 尚未切到 working 时必须保留 pendingStart，避免抢发下一条。
      const preservePendingStart = !busy && !lastActuallyRunning;
      lastBusyThreadId = tid;
      lastActuallyRunning = actuallyRunning;
      setTerminalQueueViewBusy(tid, busy, preservePendingStart ? { preservePendingStart: true } : undefined);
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
        showToast("未检测到 CLI 响应，请放大终端窗口确认");
      }
    }, 6000);
    const ok = await sendTerminalKeySteps(tab, steps);
    if (!ok) {
      if (askSubmitTimer !== undefined) {
        window.clearTimeout(askSubmitTimer);
        askSubmitTimer = undefined;
      }
      if (untrack(submittingAskKey) === key) setSubmittingAskKey(null);
      showToast("未能写入终端，请放大终端窗口回答");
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
        showToast("未检测到 Codex 响应，请放大终端窗口确认");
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

  const handleSubmitAsk = (ask: AgyAskBlock, submissions: AgyAskSubmissionItem[]) => {
    enableBottomFollow();
    return isCodexSession()
      ? sendCodexAskAction(ask, () => api.submitCodexTerminalAsk(props.threadId, ask.id, submissions))
      : sendAskSteps(ask, buildAgyAskKeySteps(ask.questions, submissions));
  };

  const handleSkipAsk = (ask: AgyAskBlock) => {
    enableBottomFollow();
    return isCodexSession()
      ? sendCodexAskAction(ask, () => api.skipCodexTerminalAsk(props.threadId, ask.id))
      : sendAskSteps(ask, buildAgyAskSkipSteps(ask.questions.length));
  };

  const handleFocusTerminal = () => {
    if (isCliSession()) {
      setPipMode("expanded");
      requestAnimationFrame(() => activeTerminalTab()?.terminal.focus());
      return;
    }
    activeTerminalTab()?.terminal.focus();
  };

  const waitForAgyStartupReady = async (tid: string, tab: TerminalTab): Promise<boolean> => {
    const strictReady = isAgyMode() || isCodexMode();
    const deadline = Date.now() + (strictReady ? 45_000 : 12_000);
    while (!disposedView && props.threadId === tid && activeTerminalTab() === tab && !tab.disposed) {
      if (tab.status() === "error" || tab.status() === "exited" || (tab.status() !== "running" && tab.error())) return false;
      const phase = phaseSessionId() === tab.id ? agyPhase() : null;
      if (phase === "error" && settledIdleSessionId() !== tab.id) return false;
      if (tab.status() === "running" && (settledIdleSessionId() === tab.id || isRunningAgyPhase(phase) || (tab.cliReady?.() && phase !== "error"))) return true;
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
    if (!tab || switchingAgyModel(props.threadId)) return false;
    tab.allowInitialAutoSend = false;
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
          allowEditorFastPath: () => pastedImagePaths.length === 0,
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
      if (preparedBrief?.injected) {
        const userTyped = promptDisplayOf(payload) ?? promptDisplayOf(displayPrompt) ?? displayPrompt;
        rememberPromptDisplay(outboundPayload, userTyped);
      }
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

  // 画中画最小化时 xterm 未挂载 DOM（tab.attached 为 false），但当前会话仍在前台展示，
  // 需保护其不被后台空闲回收器误关。
  createEffect(
    () => props.threadId,
    (tid) => {
      if (!tid) return;
      return registerTerminalReclaimGuard((candidateId) => candidateId === tid);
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
    if (tab.mirror) {
      showToast("请在目标电脑上停止并恢复蜂群");
      return;
    }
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
      if (untrack(() => state.threads.some((item) => item.id === tid)) && !group.peekTabs().some((item) => !item.disposed)) {
        const nextTab = createTerminalTab(group, tid, targetCwd, opts);
        void ensureTerminalTabStarted(nextTab).catch(() => {});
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
      default: {
        const tabStatus = activeTerminalTab()?.status();
        if (tabStatus === "error") return { label: "启动失败", tone: "error" };
        if (tabStatus === "exited") return { label: "已退出", tone: "idle" };
        if (tabStatus === "starting") return { label: "启动中…", tone: "waiting" };
        return isAgyModelStarting()
          ? { label: "加载模型中…", tone: "waiting" }
          : isDevinSessionStarting() || isCodexSessionStarting()
            ? { label: "启动中…", tone: "waiting" }
            : { label: "空闲", tone: "idle" };
      }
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
      if (tab?.mirror && (!await confirmRemoteStart(tab, true) || disposedView ||
          props.threadId !== tid || tab !== activeTerminalTab())) return;
      // While replacing the disconnected viewer, the PiP mount effect must
      // not claim the temporarily empty group and initiate another lookup.
      if (tab?.mirror) setStartingSavedCli(true);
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
        expectedCli: cliKind(),
        confirmedStart: !!tab?.mirror,
      };
      if (tab) {
        await closeTerminalTab(group, tab);
      }
      if (tab?.mirror && tab.target !== hostWindowTarget()) return;
      if (untrack(() => state.threads.some((item) => item.id === tid)) && !group.peekTabs().some((item) => !item.disposed)) {
        const nextTab = createTerminalTab(group, tid, targetCwd, opts);
        void ensureTerminalTabStarted(nextTab).catch(() => {});
      }
      if (!disposedView) showToast(`正在恢复 ${cliDisplayName()} 会话…`);
    } catch (error) {
      if (!disposedView) showToast(`恢复 CLI 会话失败：${String(error)}`);
    } finally {
      setStartingSavedCli(false);
      resumingCli = false;
    }
  };

  let lastCliGroupsThreadId = untrack(() => props.threadId);
  const cliGroups = createMemo<ReturnType<typeof cliTurnsToGroups>>((prev = []) => {
    const tid = props.threadId;
    const basePrev = tid === lastCliGroupsThreadId ? prev : [];
    lastCliGroupsThreadId = tid;
    return isCliSession()
      ? cliTurnsToGroups(
          displayedTurns(),
          {
            running: isActuallyRunning() || hasPendingOptimistic(),
            phase: agyPhase(),
          },
          basePrev,
        )
      : [];
  });

  // 轮次、进度、提问卡片状态或回复实际变化时保持吸底跟随（仅同一会话内内容变化触发，切换会话或阶段转 idle 不重复强写 scrollTop）。
  createEffect(() => {
    const tid = props.threadId;
    const groups = cliGroups();
    const turns = displayedTurns();
    const lastTurn = turns[turns.length - 1];
    const asksSig = (lastTurn?.asks ?? []).map((a) => `${a.id}:${a.status}`).join(",");
    const last = groups[groups.length - 1];
    const lastBody = last?.body[last.body.length - 1];
    const lastTextLen = lastBody && "text" in lastBody ? (lastBody as { text: string }).text.length : 0;
    const lastBodyId = lastBody?.id ?? -1;
    const lastBodyStatus = lastBody && "status" in lastBody ? (lastBody.status ?? "") : "";
    const preAskCount = last?.preAskBodyCount ?? -1;
    return [
      tid,
      groups.length,
      last?.body.length ?? 0,
      last?.turn?.id ?? -1,
      lastTextLen,
      asksSig,
      lastBodyId,
      lastBodyStatus,
      preAskCount,
    ] as const;
  }, (next, prev) => {
    if (!prev || prev[0] !== next[0] || prev[1] === 0) return;
    if (
      next[1] === prev[1] &&
      next[2] === prev[2] &&
      next[3] === prev[3] &&
      next[4] === prev[4] &&
      next[5] === prev[5] &&
      next[6] === prev[6] &&
      next[7] === prev[7] &&
      next[8] === prev[8]
    ) {
      return;
    }
    scheduleBottomPin();
  });

  createEffect(
    () => props.threadId,
    () => {
      setStickToBottom(true);
    },
  );

  const pendingStatusText = () => {
    if (agyPhase() === "reviewing") {
      return `${cliDisplayName()} 正在等待确认，请放大终端查看…`;
    }
    const subagents = agyLiveSubagentCount() ?? 0;
    if (subagents > 0) {
      if (agyHasSwarm() || !!agySwarmDisplay()) {
        return isCoordinatorBusy()
          ? `蜂群协调中（协调者与 ${subagents} 个成员执行中）…`
          : `蜂群协作中（${subagents} 个成员执行中）…`;
      }
      return `${cliDisplayName()} 有 ${subagents} 个子代理执行中…`;
    }
    if (agyPhase() === "tool_use") {
      return `${cliDisplayName()} 正在调用工具…`;
    }
    return `${cliDisplayName()} 正在执行…`;
  };

  // 向标签栏与活动面板上报当前终端 CLI 运行阶段（运行/等待确认/错误/子代理）。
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
          modelLabel,
        },
      };
    },
    ({ tid, info }) => {
      reportThreadCliLive(tid, info);
    },
  );

  // 仅焦点分屏向顶栏与右键菜单注册当前终端会话操作（CLI 接入全局唯一右侧栏）。
  createEffect(
    () => {
      if (!isFocused()) return null;
      const tid = props.threadId;
      const cli = isCliSession();
      const cliName = cliDisplayName();
      const wsOpen = workspaceLayout.open;
      const modelLabel = isAgySession()
        ? (agyLiveModelLabel() || agyModelLabel())
        : isDevinSession()
          ? (agyLiveModelLabel() || devinModelLabel())
          : isCodexSession()
            ? (agyLiveModelLabel() || codexModelLabel())
            : "";
      return { tid, cli, cliName, modelLabel, wsOpen, mirror: activeTerminalTab()?.mirror };
    },
    (snap) => {
      if (!snap) return;
      registerCurrentSessionActions({
        threadId: snap.tid,
        kind: "terminal",
        cliLabel: snap.cli ? snap.cliName : "终端",
        modelLabel: snap.modelLabel,
        canResumeCli: snap.cli && !snap.mirror,
        resumeCliSession: () => { void resumeCliSession(); },
        canToggleWorkspace: true,
        workspaceOpen: snap.wsOpen,
        toggleWorkspace: () => setWorkspaceLayout({ open: !workspaceLayout.open }),
        stopTask: handleStop,
        toggleStar: () => { void toggleStar(); },
      });
    },
  );
  onCleanup(() => {
    unregisterCurrentSessionActions(props.threadId);
  });

  const terminalStatusSummary = () =>
    isAgyMode()
      ? agyStatusSummary()
      : isDevinMode()
        ? devinStatusSummary()
        : isCodexMode()
          ? codexStatusSummary()
          : undefined;

  const composerAutoFocus = createMemo(() => isFocused() && pipMode() !== "expanded");
  const composerNativeImagePaste = createMemo(() => isAgySession() || isCodexSession());
  const composerWaitingAsk = createMemo(
    () => !!activePendingAsk() && agyPhase() !== "idle" && agyPhase() !== "error",
  );
  const modelLocked = () => !terminalReady() || isAgyStarting() || isComposerRunning()
    || composerWaitingAsk() || agyPhase() === "reviewing" || !!currentQueuedPrompts().length
    || switchingAgyModel(props.threadId);
  const activeModelId = () => {
    const label = agyLiveModelLabel();
    if (!label) return agyModel() || "default";
    return agyModelFromLabel(label, state.modelOptions.antigravity) || label;
  };
  const pickAgyModel = async (model: string) => {
    const thread = props.threadId;
    if (modelLocked() || !model) return;
    try {
      const label = await switchAgyModel(thread, model);
      if (!disposedView && props.threadId === thread) setAgyLiveModelLabel(label);
    } catch (err) {
      showToast(String(err));
    }
  };
  const composerSupportsSteer = createMemo(
    () =>
      isActuallyRunning() &&
      agyPhase() !== "reviewing" &&
      (isDevinSession() || isAgySession() || isCodexSession()),
  );
  const composerSteerKeyLabel = createMemo(() =>
    isDevinSession() || isCodexSession() || !isCoordinatorBusy() ? "Enter" : "Alt+M",
  );

  return (
    <Show
      when={isCliSession()}
      fallback={
        <main class="chat terminal-session-view" data-pane-thread-id={props.threadId}>
          <div class="chat-shell">
            <div class="terminal-agy-workspace">
              <Show when={showComposer()}>
                <section class="terminal-agy-pane">
                  <div class="terminal-composer-dock">
                    <TerminalComposer
                      threadId={props.threadId}
                      agy={false}
                      cliLabel={cliDisplayName()}
                      autoFocus={false}
                      autoSendState={autoSendState()}
                      starting={false}
                      terminalReady={terminalReady()}
                      waitingAsk={false}
                      running={isComposerRunning()}
                      supportsSteer={false}
                      canStop={canStop()}
                      onStop={handleStop}
                      onSend={handleComposerSend}
                    />
                  </div>
                </section>
              </Show>
              <div ref={bindTerminalBodyRef} class="terminal-session-body">
                <WorkspaceTerminal
                  cliKind={cliKind()}
                  threadId={props.threadId}
                  cwd={cwd()}
                  initCommand={initCommand()}
                  altScreen={false}
                  autoFocus={isFocused()}
                  statusSummary={terminalStatusSummary()}
                  agentStateLabel={agentState()?.label}
                  agentStateTone={agentState()?.tone}
                  fontSize={state.settings?.terminalFontSize ?? 13}
                />
              </div>
            </div>
          </div>
        </main>
      }
    >
      <main class="chat cli-chat-view" data-pane-thread-id={props.threadId}>
        <div class="chat-shell">
          <div class="chat-primary">
            <div ref={pipHostRef} class="cli-pip-stage-host">
              <Show when={isSteinsTheme(state.theme)}><SteinsChatHeader /></Show>
              <Show when={isFateTheme(state.theme)}>
                <Loading>
                  <FateHeader threadId={props.threadId} title={currentMeta()?.title || undefined} />
                </Loading>
              </Show>
              <div ref={chatBodyRef} class="chat-body">
                <HtmlTranscript
                  ref={(handle) => { transcriptRef = handle; setTranscriptReady(true); }}
                  threadId={props.threadId}
                  groups={cliGroups()}
                  permissions={[]}
                  running={isActuallyRunning() || hasPendingOptimistic()}
                  readOnly
                  loading={turnsLoadedThreadId() !== props.threadId && displayedTurns().length === 0 && !!cliConversationId()}
                  preview={false}
                  onReturnToCurrent={enableBottomFollow}
                  onScroll={(top, max, user) => {
                    if (user) {
                      setStickToBottom((prev) => resolveUserScrollStick(lastScrollTop, top, max, prev));
                    }
                    lastScrollTop = top;
                  }}
                  onBrowseDetail={cancelBottomFollow}
                  emptyHint={`在下方输入任务，${cliDisplayName()} 将在 ${cwdDisplay()} 中工作。`}
                  renderTurnBeforeConclusion={(_group, idx) => {
                    const beforeAsks = () => partitionCliTurnAsks(displayedTurns()[idx]).beforeConclusion;
                    return (
                      <Show when={beforeAsks().length > 0}>
                        <div class="cli-turn-extras cli-turn-asks-before">
                          <div class="terminal-agy-asks">
                            <For each={beforeAsks()} keyed={(ask) => ask.id}>
                              {(ask) => (
                                <TerminalAgyAskCard
                                  ask={ask()}
                                  cliLabel={cliDisplayName()}
                                  interactive={false}
                                  submitting={threadScopedAskId(submittingAskKey()) === ask().id}
                                  touchedInTerminal={threadScopedAskId(touchedAskKey()) === ask().id}
                                  terminalReady={terminalReady()}
                                  agyPhase={agyPhase()}
                                  onSubmit={handleSubmitAsk}
                                  onSkip={handleSkipAsk}
                                  onFocusTerminal={handleFocusTerminal}
                                />
                              )}
                            </For>
                          </div>
                        </div>
                      </Show>
                    );
                  }}
                  renderTurnExtras={(_group, idx) => {
                    const turn = () => displayedTurns()[idx];
                    const isLast = () => idx === displayedTurns().length - 1;
                    const allAsks = () => turn()?.asks ?? [];
                    const afterAsks = () => partitionCliTurnAsks(turn()).afterConclusion;
                    const hasPendingAsk = () => allAsks().some((a) => a.status === "pending");
                    const showPendingStrip = () =>
                      !isMobileViewport() && !hasPendingAsk() &&
                      isLast() &&
                      (isRunningAgyPhase(agyPhase()) || hasPendingOptimistic());
                    const showErrorNote = () =>
                      isLast() &&
                      !showPendingStrip() &&
                      !hasPendingAsk() &&
                      agyPhase() === "error" &&
                      !(turn()?.responses?.length || turn()?.response);
                    return (
                      <Show when={afterAsks().length > 0 || showPendingStrip() || showErrorNote()}>
                        <div class="cli-turn-extras">
                          <Show when={afterAsks().length > 0}>
                            <div class="terminal-agy-asks">
                              <For each={afterAsks()} keyed={(ask) => ask.id}>
                                {(ask) => (
                                  <TerminalAgyAskCard
                                    ask={ask()}
                                    cliLabel={cliDisplayName()}
                                    interactive={
                                      (isAgySession() || isCodexSession()) &&
                                      ask().status === "pending" &&
                                      activePendingAsk()?.id === ask().id &&
                                      terminalReady() &&
                                      agyPhase() !== "idle" &&
                                      agyPhase() !== "error"
                                    }
                                    submitting={threadScopedAskId(submittingAskKey()) === ask().id}
                                    touchedInTerminal={threadScopedAskId(touchedAskKey()) === ask().id}
                                    terminalReady={terminalReady()}
                                    agyPhase={agyPhase()}
                                    onSubmit={handleSubmitAsk}
                                    onSkip={handleSkipAsk}
                                    onFocusTerminal={handleFocusTerminal}
                                  />
                                )}
                              </For>
                            </div>
                          </Show>
                          <Show when={showPendingStrip()}>
                            <div class="terminal-agy-pending" role="status">
                              <span class="terminal-agy-pulse" aria-hidden="true" />
                              <span>{pendingStatusText()}</span>
                              <button
                                type="button"
                                class="terminal-agy-pending-board"
                                title={`放大 ${cliDisplayName()} 终端窗口`}
                                onClick={handleFocusTerminal}
                              >
                                查看终端
                              </button>
                              <Show when={isAgySession() && (agyHasSwarm() || !!agySwarmDisplay()) && terminalReady()}>
                                <button
                                  type="button"
                                  class="terminal-agy-pending-board"
                                  title="放大终端并打开/关闭蜂群看板（Alt+S）"
                                  onClick={handleToggleSwarmBoard}
                                >
                                  看板
                                </button>
                              </Show>
                              <Show when={isSwarmParked() && isAgySession() && terminalReady()}>
                                <button
                                  type="button"
                                  class="terminal-agy-pending-board"
                                  title="放大终端并打开 /agents 查看或按 K 终止单个蜂群成员"
                                  onClick={handleOpenSwarmAgents}
                                >
                                  管理
                                </button>
                              </Show>
                              <Show when={canStop()}>
                                <button
                                  type="button"
                                  class="terminal-agy-pending-stop"
                                  title={isSwarmParked() ? "停止蜂群（中止后台成员并恢复会话）" : (isDevinSession() ? "停止当前任务（向 Devin CLI 发送两次 Esc）" : "停止当前任务（向 CLI 发送 Esc）")}
                                  onClick={handleStop}
                                >
                                  停止
                                </button>
                              </Show>
                            </div>
                          </Show>
                          <Show when={showErrorNote()}>
                            <div class="terminal-agy-status-note">
                              本轮执行出错，请点击画中画放大终端查看详情
                            </div>
                          </Show>
                        </div>
                      </Show>
                    );
                  }}
                />
              </div>
              <Show when={showTerminal()}>
                <TerminalPipOverlay
                  cliKind={cliKind()}
                  threadId={props.threadId}
                  mode={isMobileViewport() && pipMode() !== "expanded" ? "minimized" : pipMode()}
                  restoreMode={pipRestoreMode()}
                  onModeChange={setPipMode}
                  cliLabel={cliDisplayName()}
                  cwd={cwd()}
                  initCommand={initCommand()}
                  altScreen={isAgySession() || isCodexSession()}
                  statusSummary={terminalStatusSummary()}
                  agentStateLabel={agentState()?.label}
                  agentStateTone={agentState()?.tone}
                  attention={
                    agyPhase() === "reviewing" ||
                    agyPhase() === "error" ||
                    activeTerminalTab()?.status() === "error"
                  }
                  focused={isFocused()}
                  fontSize={state.settings?.terminalFontSize ?? 13}
                  hostEl={() => pipHostRef}
                  onTerminalBodyRef={bindTerminalBodyRef}
                />
              </Show>
            </div>
            <footer class="chat-foot">
              <Show when={disconnected()} keyed>
                {tab => <RemoteTerminalNotice tab={tab} cli start={() => void resumeCliSession()} />}
              </Show>
              <Show when={!isMobileViewport() && (isAgySession() || isCodexSession())}>
                <div class="chat-foot-meta-row">
                  <SessionDelegateBar threadId={props.threadId} />
                </div>
              </Show>
              <TerminalComposer
                threadId={props.threadId}
                mobileStatus={agentState()?.label || (isComposerRunning() ? "执行中" : "就绪")}
                mobileTerminal={showTerminal() ? handleFocusTerminal : undefined}
                restoreDraft={restoredDraft()?.threadId === props.threadId ? restoredDraft() : null}
                barSlot={
                  <>
                    <Show when={isMobileViewport() && (isAgySession() || isCodexSession())}>
                      <SessionDelegateBar threadId={props.threadId} />
                    </Show>
                    <Show when={isAgySession()}>
                      <Show when={isAgyMode()}>
                        <div class="terminal-agy-model-picker">
                          <SearchSelect
                            prefix={switchingAgyModel(props.threadId) ? "切换中" : "模型"}
                            title={modelLocked() ? "请等待当前轮次结束后切换模型" : "切换当前反重力 CLI 会话的模型"}
                            value={activeModelId()}
                            fallbackLabel={agyLiveModelLabel() || agyModelLabel() || "CLI 默认"}
                            options={modelChoices("antigravity").filter(m => !!m.value).map(m => ({
                              value: m.value, label: m.name || m.value, title: m.value,
                            }))}
                            onOpen={() => void ensureModelOptions("antigravity")}
                            onChange={model => void pickAgyModel(model)}
                            disabled={modelLocked()}
                            searchable
                            wide
                            portal
                          />
                        </div>
                      </Show>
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
                    <Show when={!isMobileViewport() && !disconnected()}>
                      <button
                        type="button"
                        class={["terminal-composer-attach", "terminal-pip-toggle", { active: pipMode() !== "minimized" }]}
                        title={
                          pipMode() === "expanded"
                            ? "缩回画中画小窗"
                            : pipMode() === "pip"
                              ? "放大 CLI 终端进行操作"
                              : pipRestoreMode() === "expanded"
                                ? "恢复放大 CLI 终端"
                                : "显示 CLI 画中画小窗"
                        }
                        onClick={() =>
                          setPipMode((m) => (m === "minimized" ? pipRestoreMode() : m === "pip" ? "expanded" : "pip"))
                        }
                      >
                        <IconTerminal size={13} />
                        <span>
                          {pipMode() === "expanded"
                            ? "缩回小窗"
                            : pipMode() === "pip"
                              ? "放大终端"
                              : pipRestoreMode() === "expanded"
                                ? "恢复终端"
                                : "终端小窗"}
                        </span>
                      </button>
                    </Show>
                  </>
                }
                agy
                nativeImagePaste={composerNativeImagePaste()}
                cliLabel={cliDisplayName()}
                autoFocus={composerAutoFocus()}
                autoSendState={autoSendState()}
                starting={isAgyStarting()}
                terminalReady={composerReady()}
                waitingAsk={composerWaitingAsk()}
                running={isComposerRunning()}
                supportsSteer={composerSupportsSteer()}
                steerKeyLabel={composerSteerKeyLabel()}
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
                isStageCommand={isStageCommand}
                isStageOnlyCommand={isStageOnlyCommand}
                onStageSubmit={handleStageSubmit}
                onEnqueue={(text, images) => enqueueTerminalPrompt(props.threadId, text, images)}
                onWithdrawQueued={(item) => removeTerminalQueuedPrompt(item.id)}
                onSendQueuedNow={(item, steerNow) => {
                  void dispatchTerminalQueuedPrompt(item, steerNow);
                }}
              />
            </footer>
          </div>
        </div>
      </main>
    </Show>
  );
}
