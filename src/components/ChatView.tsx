import { useMobileDismiss } from "../starlink/mobileHistory";
import { Shinjuku, FateHeader } from "./ThemeScenes";
import { message, save } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, flush, For, onCleanup, onSettled, Show, Loading, untrack } from "solid-js";
import { Portal } from "@solidjs/web";
import { api } from "../ipc";
import { isStarlinkActive } from "../starlink/bridge";
import { workspaceLayout, setWorkspaceLayout } from "../workspaceLayout";
import {
  cancelTurn,
  chatScrollToBottomSignal,
  createThreadViewAccessor,
  ensureHistoryItems,
  loadAdjacentThreadHistory,
  revealOlderThreadItem,
  returnToThreadHistoryTail,
  isSubagentThread,
  openThread,
  pickThreadModel,
  refreshThreads,
  reloadPaneThread,
  searchReveal,
  sendPrompt,
  sendPromptTo,
  setSearchReveal,
  setState,
  state,
  timeMachineChangedSignal,
} from "../store";
import { registerCurrentSessionActions, unregisterCurrentSessionActions } from "../sessionTabsStore";
import { mountSessionShortcuts, setShortcutCaptureActive } from "../sessionShortcuts";
import { resolveUserScrollStick } from "../scrollStick";
import { chainGroupAnchor } from "../threadDisplay";
import { groupAtY } from "../transcriptViewport";
import {
  clearTimeMachinePreview,
  getCachedTimeline,
  getTimeMachinePreview,
  refreshTimeMachineTimeline,
  registerTimeMachineScrollHandler,
  rightDockShowTimeline,
  setRightDockShowTimeline,
} from "../timeMachineState";
import type { Item } from "../types";
import { agentLabel } from "../utils";
import { isMobileViewport } from "../responsive";
import { HtmlTranscript, type HtmlTranscriptHandle } from "./HtmlTranscript";
import { chatReadingPositions } from "../chatReadingPositions";
import { Composer } from "./Composer";
import { isFateTheme, isSteinsTheme } from "../themes";
import { SteinsChatHeader } from "./SteinsHome";
import { effectsReady } from "../themeEffects";
import { IconBroadcast } from "./icons";
import { PermissionCard } from "./PermissionCard";
import { LayoutBack } from "./LayoutPanel";
import { PlanActionCard } from "./PlanActionCard";
import { SessionDelegateBar } from "./SessionDelegateBar";
import { ShareModal } from "./ShareModal";
import { fmtTokens, groupItems } from "./TurnGroup";
import { interruptedTurn } from "../turnResume";

function fmtSessionCost(n: number, incomplete = false, precisionRef = n): string {
  const prefix = incomplete ? "≥$" : "$";
  if (!(precisionRef > 0) && !(n > 0)) return `${prefix}0.00`;
  const ref = precisionRef > 0 ? precisionRef : n;
  return `${prefix}${n.toFixed(ref < 0.0001 ? 6 : ref < 1 ? 4 : 2)}`;
}


export interface ChatViewProps {
  threadId?: string;
  focused?: boolean;
}


export function ChatView(props: ChatViewProps = {}) {
  const threadId = () => props.threadId ?? state.currentId ?? "";
  const isFocused = () => props.focused !== false;
  const view = createThreadViewAccessor(threadId);
  const isSubagent = () => isSubagentThread(threadId());

  let transcriptRef: HtmlTranscriptHandle | undefined;
  const [transcriptReady, setTranscriptReady] = createSignal(false);
  const [stickToBottom, setStickToBottom] = createSignal(true);
  const [pager,setPager] = createSignal({id:"",busy:false,error:""});
  let pageGeneration = 0;
  let revealGeneration = 0;
  onCleanup(() => { pageGeneration++; revealGeneration++; });

  let sparseFirst = "", sparsePages = 0, sparseCursor = "";
  const loadPage = (direction: "before" | "after", automatic = false) => {
    const id = threadId();
    if (!id || view.loadingThread() || previewItems() ||
        !(direction === "before" ? view.canLoadOlderHistory() : view.canLoadNewerHistory())) return;
    if (pager().id === id && (pager().busy || automatic && pager().error)) return;
    const generation = ++pageGeneration;
    setPager({id,busy:true,error:""});
    let error = "";
    void loadAdjacentThreadHistory(id,direction).catch(reason => { error = String(reason); }).finally(() => {
      if (generation === pageGeneration && id === threadId()) setPager({id,busy:false,error});
    });
  };


  // A detached reader never asks for the tail. A genuinely sparse cold/replaced
  // tail gets at most two adjacent pages; exact cursor de-duplication also covers
  // ResizeObserver, streaming layout and failed page requests. Manual paging remains available.
  function fillSparseTail() {
    const id = threadId(), cursor = view.olderHistoryCursor();
    if (!id || !cursor || !isFocused() || view.canLoadNewerHistory() ||
      view.loadingThread() || previewItems() || pager().busy || pager().error) return;
    const key = JSON.stringify([id,cursor.revision]);
    if (sparseFirst !== key) { sparseFirst = key; sparsePages = 0; sparseCursor = ""; }
    const edge = String(cursor.before);
    if (sparsePages >= 2 || sparseCursor === edge) return;
    sparsePages++; sparseCursor = edge;
    loadPage("before",true);
  }

  mountSessionShortcuts({
    allowedActions: ["selectModel"],
    onSelectProject: () => {},
    onSelectModel: (agentKind, model) => {
      if (!isFocused() || state.settings?.simpleMode) return;
      void pickThreadModel(agentKind, model);
    },
  });

  let scrollQueued = false;
  let lastScrollTop = 0;

  const permissions = createMemo(() => {
    const id = threadId();
    return id ? state.permissions.filter((p) => p.threadId === id) : [];
  });

  const previewState = () => getTimeMachinePreview(threadId());
  const previewItems = () => previewState()?.items ?? null;
  const previewCheckpointId = () => previewState()?.checkpointId ?? null;
  const displayedItems = (): Item[] => previewItems() ?? view.items();
  const groups = createMemo<ReturnType<typeof groupItems>>(
    (prev = []) => groupItems(displayedItems(), prev),
  );
  const isRunning = () => !!(threadId() && state.running[threadId()]);
  // 上一轮停在中断处（用户停止/出错/进程被杀）时，在断点后给一个「继续」，
  // 免去每次手动输入；发送内容就是一条普通的「继续」。
  const interrupted = createMemo(
    () => !previewItems() && !view.canLoadNewerHistory() && !view.loadingThread() && !isRunning() && interruptedTurn(displayedItems()),
  );
  const timeStops = createMemo(() => {
    let turn = 0;
    return groups().flatMap((group, index) => {
      if (!group.user) return [];
      turn++;
      const text = group.user.text.slice(0, 160).replace(/\s+/g, " ").trim();
      return [{ index, turn, label: text || `第 ${turn} 轮` }];
    });
  });
  const timeStopIndices = createMemo(() => timeStops().map(stop => stop.index));
  const [, setActiveTimeIndex] = createSignal(-1);
  const latestTimeIndex = () => timeStops().at(-1)?.index ?? -1;

  const syncTimeCursor = () => {
    const stops = timeStops();
    if (stops.length === 0) { setActiveTimeIndex(-1); return; }
    if (!transcriptRef) return;
    const groupIndex = transcriptRef.activeGroup();
    setActiveTimeIndex(stops[groupAtY(timeStopIndices(), groupIndex)].index);
  };

  const travelTo = (index: number) => {
    cancelBottomFollow();
    transcriptRef?.scrollToGroup(index);
    syncTimeCursor();
  };

  const returnToNow = () => {
    if (view.canLoadNewerHistory()) {
      const id = threadId();
      revealGeneration++;
      void returnToThreadHistoryTail(id).then(() => {
        if (threadId() === id && !view.canLoadNewerHistory()) enableBottomFollow();
      });
      return;
    }
    enableBottomFollow();
    setActiveTimeIndex(latestTimeIndex());
  };

  const isAtBottom = () => transcriptRef?.isAtBottom() ?? true;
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

  // 向共享时间线面板注册本列滚动回调
  createEffect(threadId, (id) => {
    if (!id) return;
    const unregister = registerTimeMachineScrollHandler(id, {
      scrollToPrompt: (promptIndex,itemId) => {
        if (itemId == null) {
          const stop = timeStops()[promptIndex];
          if (stop) travelTo(stop.index);
          return;
        }
        const generation = ++revealGeneration;
        const active = () => generation === revealGeneration && threadId() === id && !previewItems();
        void revealOlderThreadItem(id,itemId,active).then(found => {
          if (!found || !active()) return;
          flush();
          const index = groups().findIndex(group => group.user?.id === itemId);
          if (index >= 0) travelTo(index);
        }).catch(() => {});
      },
      returnToNow,
    });
    onCleanup(unregister);
  });

  // 会话累计 token 用量：直接对当前展示的 turn 项求和。
  const tokenStats = createMemo(() => {
    let total = 0;
    let read = 0;
    let output = 0;
    let cacheRead = 0;
    let cacheWrite = 0;
    let costUsd: number | null = null;
    let incomplete = false;
    for (const it of displayedItems()) {
      if (it.type !== "turn") continue;
      total += it.totalTokens ?? 0;
      const cr = it.cacheReadTokens ?? 0;
      const cw = it.cacheWriteTokens ?? 0;
      read += Math.max(0, (it.inputTokens ?? 0) - cr - cw);
      output += it.outputTokens ?? 0;
      cacheRead += cr;
      cacheWrite += cw;
      if (typeof it.costUsd === "number" && Number.isFinite(it.costUsd)) costUsd = (costUsd ?? 0) + it.costUsd;
      incomplete ||= !!(it.unpricedTokens || it.unknownRequests);
    }
    return { total, read, output, cacheRead, cacheWrite, costUsd, incomplete };
  });
  // 本轮进行中的实时用量（Lyra 流式上报；预览历史分支时不混入当前轮）。
  const liveUsage = () => (previewItems() ? null : view.liveUsage());
  const totalTokens = createMemo(() => {
    const total = tokenStats().total + (liveUsage()?.totalTokens ?? 0);
    return Number.isFinite(total) ? Math.max(0, Math.round(total)) : 0;
  });
  const totalTokensTitle = () => {
    const s = tokenStats();
    const parts = [`读取 ${fmtTokens(s.read)}`, `写入 ${fmtTokens(s.output)}`];
    if (s.cacheRead > 0) parts.push(`缓存读取 ${fmtTokens(s.cacheRead)}`);
    if (s.cacheWrite > 0) parts.push(`缓存写入 ${fmtTokens(s.cacheWrite)}`);
    const live = liveUsage();
    if (live?.totalTokens) parts.push(`本轮进行中 ${fmtTokens(live.totalTokens)}`);
    const scope = previewItems() ? "当前预览的历史节点" : view.hasPartialHistory() ? "已加载的会话记录" : "本会话";
    return `${scope}累计 token 用量\n${parts.join(" / ")} tokens`;
  };
  const legacyPartsKey = createMemo(() => {
    const parts = displayedItems().flatMap(it => {
      if (it.type !== "turn" || it.costUsd != null) return [];
      const cacheRead = Math.max(0, Math.round(it.cacheReadTokens ?? 0));
      const cacheWrite = Math.max(0, Math.round(it.cacheWriteTokens ?? 0));
      const input = Math.max(0, Math.round(it.inputTokens ?? 0) - cacheRead - cacheWrite);
      const output = Math.max(0, Math.round(it.outputTokens ?? 0));
      return input + output + cacheRead + cacheWrite > 0 ? [{ input, output, cacheRead, cacheWrite }] : [];
    });
    return parts.length ? JSON.stringify({ threadId: threadId(), model: view.model(), parts }) : "";
  });
  const [legacyPrice, setLegacyPrice] = createSignal<{ key: string; cost: number }>();
  createEffect(legacyPartsKey, key => {
    if (!key) return;
    const { model, parts } = JSON.parse(key) as { model: string; parts: Parameters<typeof api.priceSession>[1] };
    if (!model) return;
    let cancelled = false;
    let attempts = 0;
    let timer: number | undefined;
    const run = () => void api.priceSession(model, parts).then(cost => {
      if (cancelled) return;
      if (typeof cost === "number" && Number.isFinite(cost)) { setLegacyPrice({ key, cost }); return; }
      if (++attempts < 5) timer = window.setTimeout(run, 5000);
    }).catch(() => {});
    run();
    return () => { cancelled = true; window.clearTimeout(timer); };
  });
  const sessionEstimate = createMemo(() => {
    const history = tokenStats();
    const live = liveUsage();
    const key = legacyPartsKey();
    const legacy = legacyPrice();
    const oldCost = legacy?.key === key ? legacy.cost : null;
    if (!key && history.costUsd == null && live?.costUsd == null) return null;
    const incomplete = history.incomplete || !!(live?.unpricedTokens || live?.unknownRequests) || (!!key && oldCost == null);
    return { usd: (oldCost ?? 0) + (history.costUsd ?? 0) + (live?.costUsd ?? 0), incomplete, oldCost };
  });
  const sessionCost = createMemo(() => {
    const estimate = sessionEstimate();
    return estimate && fmtSessionCost(estimate.usd, estimate.incomplete);
  });

  const usageAmounts = () => ({ tokens: totalTokens(), usd: sessionEstimate()?.usd ?? null });
  const [usageRoll, setUsageRoll] = createSignal<ReturnType<typeof usageAmounts> | null>(null);
  const reduceUsageMotion = window.matchMedia("(prefers-reduced-motion: reduce)");
  let usageBadge: HTMLSpanElement | undefined;
  let usageHop: Animation | undefined;
  let usageFrame: number | undefined;
  const stopUsageRoll = () => {
    if (usageFrame !== undefined) cancelAnimationFrame(usageFrame);
    usageFrame = undefined;
    usageHop?.cancel();
    usageHop = undefined;
  };
  createEffect(() => ({
    thread: view.loadingThread() || previewItems() ? null : threadId(),
    branch: timeMachineChangedSignal(),
    legacy: sessionEstimate()?.oldCost ?? null,
    amounts: usageAmounts(),
  }), (next, prev) => {
    const { tokens, usd } = next.amounts;
    const sameView = prev && next.thread !== null && prev.thread === next.thread
      && prev.branch === next.branch && prev.legacy === next.legacy;
    const dollars = (usd ?? 0) - (prev?.amounts.usd ?? 0);
    const costChanged = Math.abs(dollars) >= 1e-9;
    if (sameView && tokens === prev.amounts.tokens && !costChanged && (usd === null) === (prev.amounts.usd === null)) return;
    stopUsageRoll();
    if (!sameView || reduceUsageMotion.matches || tokens < prev.amounts.tokens || dollars <= -1e-9
        || (tokens === prev.amounts.tokens && !costChanged)) {
      setUsageRoll(null);
      return;
    }
    const from = untrack(usageRoll) ?? prev.amounts;
    const fromUsd = from.usd ?? 0;
    setUsageRoll({ tokens: from.tokens, usd: usd === null ? null : fromUsd });
    const duration = 460;
    const start = performance.now();
    usageHop = usageBadge?.animate([
      { transform: "none" },
      { transform: "translateY(-3px) scale(1.05)", offset: 0.24,
        color: "color-mix(in srgb, var(--amber) 75%, var(--text))",
        textShadow: "0 0 8px color-mix(in srgb, var(--amber) 50%, transparent)" },
      { transform: "translateY(1px)", offset: 0.59 },
      { transform: "none" },
    ], { duration, easing: "ease-out" });
    const step = (now: number) => {
      const progress = Math.max(0, (now - start) / duration);
      if (progress >= 1 || reduceUsageMotion.matches) {
        if (reduceUsageMotion.matches) usageHop?.cancel();
        usageFrame = undefined;
        setUsageRoll(null);
        return;
      }
      const eased = 1 - (1 - progress) ** 3;
      setUsageRoll({
        tokens: Math.round(from.tokens + (tokens - from.tokens) * eased),
        usd: usd === null ? null : fromUsd + (usd - fromUsd) * eased,
      });
      usageFrame = requestAnimationFrame(step);
    };
    usageFrame = requestAnimationFrame(step);
  });
  const shownSessionCost = () => {
    const estimate = sessionEstimate();
    if (!estimate) return "";
    const rolled = usageRoll()?.usd;
    return ` · ${fmtSessionCost(rolled ?? estimate.usd, estimate.incomplete, estimate.usd)}`;
  };
  onCleanup(stopUsageRoll);

  onSettled(() => {
    const scrollUpKeys = new Set(["ArrowUp", "PageUp", "Home"]);
    const scrollDownKeys = new Set(["ArrowDown", "PageDown", "End"]);
    const handleScrollKey = (event: KeyboardEvent) => {
      if (!isFocused()) return;
      const scrollsUp = scrollUpKeys.has(event.key) || (event.key === " " && event.shiftKey);
      const scrollsDown = scrollDownKeys.has(event.key) || (event.key === " " && !event.shiftKey);
      if (event.altKey || event.ctrlKey || event.metaKey) return;
      if (!scrollsUp && !scrollsDown) return;
      if (event.target instanceof Element && event.target.closest(".chat-actions")) return;
      if (transcriptRef?.hasFocusedInput()) return;
      event.preventDefault();
      transcriptRef?.scrollBy(scrollsDown ? 100 : -100);
      if (scrollsDown && isAtBottom() && !stickToBottom()) enableBottomFollow();
      else if (!isAtBottom()) cancelBottomFollow();
    };
    window.addEventListener("keydown", handleScrollKey, true);
    return () => window.removeEventListener("keydown", handleScrollKey, true);
  });

  // 按会话保留正在回看的轮次；读到末尾的会话仍随新消息吸底。
  // 初始定位由 HtmlTranscript 随 threadId 切换一次性完成，此处仅同步吸底标记，避免重复写 scrollTop。
  createEffect(threadId, (id, prevId) => {
    if (id !== prevId) {
      pageGeneration++; revealGeneration++;
      setPager({id,busy:false,error:""});
      if (chatReadingPositions.has(id)) cancelBottomFollow();
      else setStickToBottom(true);
      setActiveTimeIndex(latestTimeIndex());
    }
  });

  // 会话搜索点击命中：等目标会话加载完成后退出吸底，滚到命中消息并高亮。
  createEffect(() => {
    const hit = searchReveal();
    return hit && transcriptReady() && hit.threadId === threadId() && !view.loadingThread() && !previewItems() ? hit : null;
  }, hit => {
    if (!hit) return;
    setSearchReveal(null);
    cancelBottomFollow();
    const transcript = transcriptRef;
    const generation = ++revealGeneration;
    const active = () => generation === revealGeneration && transcript === transcriptRef &&
      threadId() === hit.threadId && !view.loadingThread() && !previewItems();
    void revealOlderThreadItem(hit.threadId,hit.itemId,active).then(found => {
      if (found && active()) transcript?.revealMatch(hit.itemId,hit.query);
    }).catch(() => {});
  });

  // 会话加载和新增轮次后，让“现在”刻度跟随最新用户轮次；回看过去时不抢走光标。
  createEffect(() => [latestTimeIndex(), stickToBottom()] as const, ([latest, following]) => {
    if (following) setActiveTimeIndex(latest);
  });

  // 主动发送新提示词时重新进入吸底，无动画直接显示最新内容（仅影响当前焦点列）。
  createEffect(chatScrollToBottomSignal, tick => {
    if (tick === 0 || !isFocused()) return;
    enableBottomFollow();
  });

  const [showShare, setShowShare] = createSignal(false);
  useMobileDismiss(showShare, () => setShowShare(false));

  const currentMeta = createMemo(() => {
    const id = threadId();
    return id ? state.threads.find((t) => t.id === id) : undefined;
  });
  const isFireThread = () => /^\[Fire\]/.test(currentMeta()?.title ?? "");
  const showTimeMachine = () => !isSubagent() && !isFireThread();

  // 焦点会话加载/刷新时间线元数据（供当前会话操作栏计数与右侧栏共享）
  createEffect(() => [threadId(), isFocused(), timeMachineChangedSignal(), showTimeMachine()] as const, ([id, focused, , canTm]) => {
    if (!id || !focused || !canTm) return;
    void refreshTimeMachineTimeline(id);
  });

  const [starUpdating, setStarUpdating] = createSignal(false);
  const roamingRole = () => currentMeta()?.roamingRole ?? null;
  const canShare = () => !!threadId() && !isSubagent() && roamingRole() !== "guest" &&
    (state.relay.connected || view.items().some(item => item.type === "assistant"));
  const canStar = () => {
    const meta = currentMeta();
    return !!meta && !meta.subagent && !meta.roamingRole;
  };
  const toggleStar = async () => {
    const meta = currentMeta();
    if (!meta || starUpdating()) return;
    const starred = !meta.starred;
    setStarUpdating(true);
    setState(s => { const thread = s.threads.find(thread => thread.id === meta.id); if (thread) thread.starred = starred; });
    try {
      await api.setThreadStarred(meta.id, starred);
    } catch (error) {
      setState(s => { const thread = s.threads.find(thread => thread.id === meta.id); if (thread) thread.starred = !starred; });
      void message(String(error), { kind: "error" });
    } finally {
      setStarUpdating(false);
    }
  };
  const [exportBusy, setExportBusy] = createSignal(false);
  const exportSession = async () => {
    const id = threadId();
    if (!id || exportBusy()) return;
    setExportBusy(true);
    try {
      const path = await save({
        title: "导出会话诊断（包含对话内容，请谨慎分享）",
        defaultPath: `nova-session-${id}.zip`,
        filters: [{ name: "ZIP 诊断包", extensions: ["zip"] }],
      });
      if (!path) return;
      if (isStarlinkActive()) {
        const dataBase64 = await api.exportThreadDiagnosticsBytes(id);
        await api.starlinkWriteLocalFile(path, dataBase64);
      } else {
        await api.exportThreadDiagnostics(id, path);
      }
      await message(`会话已导出至：${path}\n包含本地会话记录、已保存的上下文及错误日志；分享前请检查敏感内容。`, { kind: "info" });
    } catch (error) {
      await message(String(error), { kind: "error" });
    } finally {
      setExportBusy(false);
    }
  };

  const [forkSourceId, setForkSourceId] = createSignal<string | null>(null);
  const [forkTitle, setForkTitle] = createSignal("");
  const [forkBusy, setForkBusy] = createSignal(false);
  const [forkError, setForkError] = createSignal("");
  const [forkedId, setForkedId] = createSignal<string | null>(null);
  const forkUnavailable = () => !!(currentMeta()?.roamingRole);
  const startFork = () => {
    const meta = currentMeta();
    if (!meta || forkUnavailable() || forkSourceId()) return;
    const root = chainGroupAnchor(state.threads, meta);
    setForkTitle(`${root.title || meta.title} (fork)`);
    setForkError("");
    setForkedId(null);
    setForkSourceId(meta.id);
  };
  const closeFork = () => {
    if (!forkBusy()) setForkSourceId(null);
  };
  createEffect(forkSourceId, id => {
    if (!id) return;
    setShortcutCaptureActive(true);
    return () => setShortcutCaptureActive(false);
  });
  const submitFork = async () => {
    const sourceId = forkSourceId();
    const title = forkTitle().trim();
    if (!sourceId || !title || forkBusy()) return;
    flush(() => setForkBusy(true));
    setForkError("");
    try {
      let id = forkedId();
      if (!id) {
        const thread = await api.forkThread(sourceId, title);
        id = thread.id;
        setForkedId(id);
      }
      await refreshThreads();
      await openThread(id);
      setForkSourceId(null);
    } catch (error) {
      setForkError(`${forkedId() ? "副本已创建，刷新或打开失败：" : "Fork 失败："}${String(error)}`);
    } finally {
      setForkBusy(false);
    }
  };

  const mountForkDialog = () => {
    let dialog!: HTMLDialogElement;
    onSettled(() => {
      dialog.showModal();
      dialog.querySelector("input")?.select();
      return () => dialog.close();
    });
    return (element: HTMLDialogElement) => { dialog = element; };
  };

  // worktree 会话的 cwd 是 uuid 工作目录，展示时用源仓库路径更直观
  const cwdDisplay = () => currentMeta()?.worktree?.repo || view.cwd();

  const returnToCurrentTimeline = () => {
    clearTimeMachinePreview(threadId());
    returnToNow();
  };

  const [recalling, setRecalling] = createSignal(false);
  const recall = async () => {
    const id = threadId();
    if (!id || recalling()) return;
    setRecalling(true);
    try {
      await api.recallRoamingThread(id);
    } catch (e) {
      await message(String(e), { kind: "error" });
    } finally {
      setRecalling(false);
    }
  };

  // 仅焦点列向左侧当前会话卡片、顶部标签右键菜单与顶栏右侧栏按钮注册专属操作。
  createEffect(
    () => {
      if (!isFocused()) return null;
      const id = threadId();
      if (!id) return null;
      const meta = currentMeta();
      const tokens = totalTokens();
      const cost = sessionCost();
      const wsOpen = workspaceLayout.open;
      const tmOpen = wsOpen && rightDockShowTimeline();
      const roam = roamingRole();
      const sub = isSubagent();
      return {
        id,
        hasMeta: !!meta,
        modelLabel: view.model() || meta?.model || "",
        cliLabel: agentLabel(view.agentKind()),
        tokensLabel: tokens > 0 ? `${fmtTokens(tokens)} tokens${cost ? ` · ${cost}` : ""}` : "",
        worldlineCount: getCachedTimeline(id)?.checkpoints.length ?? 0,
        worldlineOpen: tmOpen,
        canWorldline: showTimeMachine(),
        canFork: !!meta && !forkUnavailable(),
        exportBusy: exportBusy(),
        canShare: canShare(),
        canToggleWorkspace: !sub && roam !== "guest",
        workspaceOpen: wsOpen && !rightDockShowTimeline(),
        canRecall: state.relay.connected && roam === "guest",
        recalling: recalling(),
        canStar: canStar(),
      };
    },
    (snap) => {
      if (!snap) return;
      registerCurrentSessionActions({
        threadId: snap.id,
        kind: "chat",
        modelLabel: snap.modelLabel,
        cliLabel: snap.cliLabel,
        tokensLabel: snap.tokensLabel,
        worldlineCount: snap.worldlineCount,
        worldlineOpen: snap.worldlineOpen,
        canWorldline: snap.canWorldline,
        toggleWorldline: () => {
          if (workspaceLayout.open && rightDockShowTimeline()) {
            setRightDockShowTimeline(false);
            setWorkspaceLayout({ open: false });
          } else {
            setRightDockShowTimeline(true);
            setWorkspaceLayout({ open: true });
          }
        },
        stopTask: () => { void cancelTurn("user_cancelled", false, snap.id); },
        canFork: snap.canFork,
        forkSession: startFork,
        exportSession: snap.hasMeta ? () => { void exportSession(); } : undefined,
        exportBusy: snap.exportBusy,
        canShare: snap.canShare,
        openShare: () => setShowShare(true),
        canToggleWorkspace: snap.canToggleWorkspace,
        workspaceOpen: snap.workspaceOpen,
        toggleWorkspace: () => {
          if (workspaceLayout.open && !rightDockShowTimeline()) {
            setWorkspaceLayout({ open: false });
          } else {
            setRightDockShowTimeline(false);
            setWorkspaceLayout({ open: true });
          }
        },
        canRecall: snap.canRecall,
        recallSession: () => { void recall(); },
        recalling: snap.recalling,
        toggleStar: snap.canStar ? () => { void toggleStar(); } : undefined,
      });
    },
  );
  onCleanup(() => {
    const id = untrack(threadId);
    if (id && untrack(isFocused)) unregisterCurrentSessionActions(id);
  });

  const hasComposerStatusBadges = () =>
    (view.agentKind() === "antigravity" && state.backendAvailability.antigravity === false) ||
    !!roamingRole();

  const continueInterrupted = () => {
    const id = threadId();
    if (!id) return;
    if (id === state.currentId) void sendPrompt("继续");
    else void sendPromptTo(id, "继续", []);
  };

  return (
    <main class="chat" data-pane-thread-id={threadId()}>
      <Show when={forkSourceId()}>
        <Portal>
          <dialog
            class="modal-backdrop"
            aria-labelledby="fork-dialog-title"
            aria-describedby="fork-dialog-description"
            aria-modal="true"
            style={{ width: "100%", height: "100%", "max-width": "none", "max-height": "none", margin: "0", padding: "0", border: "0", color: "var(--text)" }}
            ref={mountForkDialog()}
            onCancel={(event) => { event.preventDefault(); closeFork(); }}
            onMouseDown={(event) => { if (event.target === event.currentTarget) closeFork(); }}
            onKeyDown={(event) => {
              if (event.key === "Enter" && event.isComposing) event.preventDefault();
            }}
          >
            <form
              class="modal"
              style={{ width: "460px", "max-width": "calc(100vw - 32px)" }}
              aria-busy={forkBusy() ? "true" : "false"}
              onSubmit={(event) => { event.preventDefault(); void submitFork(); }}
            >
              <div class="modal-head"><span id="fork-dialog-title">Fork 会话 · 命名副本</span></div>
              <div class="modal-body">
                <p id="fork-dialog-description" class="field-hint">
                  复制整条会话及全部 Stage，新名称用于副本根会话；原会话和正在运行的任务不受影响。
                  副本沿用同一工作目录，不复制文件，也不会自动启动任务。
                </p>
                <label class="field">
                  <span class="field-label">副本根会话名称</span>
                  <input
                    class="field-input"
                    autofocus
                    required
                    value={forkTitle()}
                    readonly={forkBusy() || !!forkedId()}
                    onInput={(event) => setForkTitle(event.currentTarget.value)}
                  />
                </label>
                <Show when={forkError()}><p role="alert" class="field-hint" style={{ color: "var(--red)" }}>{forkError()}</p></Show>
              </div>
              <div class="modal-foot">
                <button type="button" class="btn" disabled={forkBusy()} onClick={closeFork}>取消</button>
                <button type="submit" class="btn primary" disabled={forkBusy() || !forkTitle().trim()}>
                  {forkBusy() ? "处理中…" : forkedId() ? "重试打开副本" : "创建副本"}
                </button>
              </div>
            </form>
          </dialog>
        </Portal>
      </Show>
      <Show when={!isSubagent() && showShare() && threadId()}>
        <ShareModal threadId={threadId()} onClose={() => setShowShare(false)} />
      </Show>

      <div class="chat-shell">
        <div class="chat-primary">
          <Show when={isSteinsTheme(state.theme)}><SteinsChatHeader /></Show>
          <Show when={effectsReady() && state.theme === "shinjuku"}>
            <Loading><Shinjuku
              thread={threadId()}
              agentKind={view.agentKind()}
              model={view.model() || currentMeta()?.model || ""}
              peer={roamingRole() === "guest" ? view.roamingPeer() : undefined}
              running={isRunning()}
              focused={isFocused()}
            /></Loading>
          </Show>
          <Show when={effectsReady() && isFateTheme(state.theme)}>
            <Loading>
              <FateHeader threadId={threadId() || undefined} title={view.title() || currentMeta()?.title || undefined} />
            </Loading>
          </Show>
          <div class="chat-body">
            <Show keyed when={!isSubagent() && threadId()}>{(id) => <LayoutBack threadId={id} />}</Show>
            <HtmlTranscript
              positions={chatReadingPositions}
              historyRevision={view.historyRevision()}
              onDropReadingAnchor={() => setStickToBottom(true)}
              onSparseTail={fillSparseTail}
              ref={(handle) => { transcriptRef = handle; setTranscriptReady(true); }}
              threadId={threadId() || null}
              groups={groups()}
              loadItems={(ids) => ensureHistoryItems(ids, threadId() || undefined)}
              permissions={permissions()}
              running={isRunning() && !previewItems()}
              readOnly={isSubagent()}
              loading={view.loadingThread()}
              loadError={view.threadLoadError()}
              onRetryLoad={() => { if (threadId()) reloadPaneThread(threadId()); }}
              historyPager={!previewItems() && view.canLoadOlderHistory() ? {
                busy: pager().id === threadId() && pager().busy,
                failed: pager().id === threadId() && !!pager().error,
                load: () => loadPage("before"),
              } : undefined}
              preview={!!previewCheckpointId()}
              onReturnToCurrent={returnToCurrentTimeline}
              onScroll={(top, max, user) => {
                if (user) {
                  setStickToBottom((prev) => resolveUserScrollStick(lastScrollTop, top, max, prev));
                  if (top < lastScrollTop && top <= 56) loadPage("before",true);
                }
                lastScrollTop = top;
                syncTimeCursor();
              }}
              onBrowseDetail={cancelBottomFollow}
              emptyHint={isSubagent() ? "分身执行记录 · 由主会话调度" : `在下方输入任务，${agentLabel(view.agentKind())} 将在 ${cwdDisplay()} 中工作。`}
            />
          </div>

          <footer class="chat-foot">
            <Show when={!isSubagent()} fallback={
              <div class="checkpoint-preview-banner">
                <span role="status">分身执行记录 · 由主会话调度{isRunning() ? " · 执行中" : ""}</span>
                <Show when={currentMeta()?.parentThreadId}>
                  {parentId => <button type="button" class="btn secondary small" onClick={() => void openThread(parentId())}>回主会话</button>}
                </Show>
              </div>
            }>
              <Show when={previewCheckpointId()}>
                <button class="checkpoint-preview-banner" onClick={returnToCurrentTimeline}>回到当前时间线</button>
              </Show>
              <Show when={interrupted()}>
                <div style={{ display: "flex", "justify-content": "center", "margin-bottom": "8px" }}>
                  <button
                    type="button"
                    class="checkpoint-preview-banner"
                    title="接着上一轮继续（等同发送一条「继续」）"
                    onClick={continueInterrupted}
                  >
                    继续上一次任务
                  </button>
                </div>
              </Show>
              <Show when={permissions().length}>
                <div style={{ "max-height": "35vh", overflow: "auto" }}>
                  <For each={permissions()}>{req => <PermissionCard req={req} />}</For>
                </div>
              </Show>
              <PlanActionCard threadId={threadId() || undefined} />
              <Show when={hasComposerStatusBadges() || (!isMobileViewport() && threadId() && roamingRole() !== "guest")}>
                <div class="chat-foot-meta-row">
                  <Show when={hasComposerStatusBadges()}>
                    <div class="chat-foot-badges">
                      <Show when={view.agentKind() === "antigravity" && state.backendAvailability.antigravity === false}>
                        <span
                          class="agent-badge backend-missing-badge"
                          title="当前 PATH 中未检测到 Antigravity CLI（agy），请安装 agy 或在「设置 → 模型后端」中配置路径"
                        >
                          agy 未安装
                        </span>
                      </Show>
                      <Show when={roamingRole()}>
                        <span
                          class={`roaming-badge ${roamingRole()}`}
                          title={
                            roamingRole() === "guest"
                              ? `漫游中：在 ${currentMeta()?.roamingPeerName ?? "队友"} 的机器上执行`
                              : `漫游中：替 ${currentMeta()?.roamingPeerName ?? "队友"} 在本机执行`
                          }
                        >
                          <IconBroadcast size={11} />
                          {roamingRole() === "guest"
                            ? `漫游 @ ${currentMeta()?.roamingPeerName ?? "队友"}`
                            : `代执行 · ${currentMeta()?.roamingPeerName ?? "队友"}`}
                        </span>
                      </Show>
                    </div>
                  </Show>
                  <Show when={!isMobileViewport() && threadId() && roamingRole() !== "guest"}>
                    <SessionDelegateBar threadId={threadId()} />
                  </Show>
                </div>
              </Show>
              <Show when={view.canLoadNewerHistory() && !previewItems()} fallback={
                <>
                  <Composer
                    threadId={threadId() || undefined}
                    focused={isFocused()}
                    vegaSource={!isSubagent() && !roamingRole() ? threadId() || undefined : undefined}
                    sessionUsage={{
                      tokens: () => usageRoll()?.tokens ?? totalTokens(),
                      rawTokens: totalTokens,
                      costText: shownSessionCost,
                      title: () => sessionCost() == null ? totalTokensTitle() : `${totalTokensTitle()}\n模型估价 ${sessionCost()}`,
                      badgeRef: (el) => { usageBadge = el; },
                    }}
                  />
                </>
              }>
                <div class="chat-foot-meta-row" aria-label="历史记录导航">
                  <button type="button" class="btn secondary small" disabled={pager().busy} onClick={() => loadPage("after")}>
                    {pager().busy ? "正在加载…" : pager().error ? "重试较新记录" : "查看较新记录"}
                  </button>
                  <button type="button" class="btn secondary small" onClick={returnToNow}>回到最新消息</button>
                </div>
              </Show>
            </Show>
          </footer>
        </div>
      </div>
    </main>
  );
}
