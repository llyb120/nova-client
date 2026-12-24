import { message } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { Portal } from "@solidjs/web";
import { api } from "../ipc";
import { buildTimeNotesPrompt } from "../builtinPrompts";
import {
  chatScrollToBottomSignal,
  chatScrollToBottomThread,
  createThread,
  createThreadViewAccessor,
  ensureHistoryItems,
  openThread,
  refreshThreads,
  sendPromptTo,
  setTimeMachineEditTarget,
  state,
  timeMachineChangedSignal,
} from "../store";
import {
  clearTimeMachinePreview,
  getCachedTimeline,
  getTimeMachinePreview,
  refreshTimeMachineTimeline,
  returnTimeMachineToNow,
  scrollTimeMachineToPrompt,
  setCachedTimeline,
  setTimeMachinePreview,
} from "../timeMachineState";
import { columnOfTab, resolveRootId } from "../sessionTabsStore";
import { resolveUserScrollStick } from "../scrollStick";
import type { AgentKind, Item, TimeMachineCheckpoint, TimeMachinePrompt } from "../types";
import { IconPencil, IconX } from "./icons";
import { TimeNotesModal } from "./TimeNotesModal";

type GraphNode = {
  id: string;
  checkpoint: TimeMachineCheckpoint | null;
  previewCheckpoint: TimeMachineCheckpoint | null;
  promptCount: number;
  currentPromptIndex: number | null;
  branchPrompts: TimeMachinePrompt[];
  title: string;
  x: number;
  y: number;
  current: boolean;
  onCurrentPath: boolean;
};

type PromptTreeNode = Omit<GraphNode, "x" | "y"> & { children: PromptTreeNode[] };
type ContextDeleteMode = "to-start" | "up" | "self" | "down" | "to-end";

export function TimeMachinePanel(props: {
  threadId: string;
  onClose?: () => void;
}) {
  const tid = () => props.threadId;
  const view = createThreadViewAccessor(tid);
  const timeline = () => getCachedTimeline(tid());
  const preview = () => getTimeMachinePreview(tid());
  const [restoringCheckpoint, setRestoringCheckpoint] = createSignal<string | null>(null);
  const [contextMenu, setContextMenu] = createSignal<{ x: number; y: number; node: GraphNode } | null>(null);
  const [showTimeNotes, setShowTimeNotes] = createSignal(false);
  const [olderPrompts, setOlderPrompts] = createSignal<{ id: string; prompts: TimeMachinePrompt[] }>();
  createEffect(() => [tid(),timeMachineChangedSignal(),view.loadingThread(),view.hasPartialHistory()] as const, ([id,,loading,partial]) => {
    setOlderPrompts(undefined);
    if (!id || loading || !partial) return;
    let cancelled = false;
    // Explicit timeline opening requires ancestral prompt ordinals; discard all other full payload once derived.
    void api.getThread(id).then(thread => {
      if (!cancelled) setOlderPrompts({id,prompts:thread.items.flatMap(item => item.type === "user" ? [{id:item.id,text:item.text}] : [])});
    }).catch(() => {});
    return () => { cancelled = true; };
  });

  let previewRequest = 0;
  let previewTimer: ReturnType<typeof setTimeout> | undefined;
  let trackRef: HTMLDivElement | undefined;
  let followLatest = true;
  let lastTrackTop = 0;
  let pinFrame = 0;
  let expectedTrackTop: number | undefined;

  const pinLatestTrack = () => {
    cancelAnimationFrame(pinFrame);
    pinFrame = requestAnimationFrame(() => {
      pinFrame = 0;
      const track = trackRef;
      if (!track) return;
      track.scrollTop = track.scrollHeight;
      expectedTrackTop = track.scrollTop;
      lastTrackTop = track.scrollTop;
    });
  };

  const onTrackScroll = () => {
    const track = trackRef;
    if (!track) return;
    const top = track.scrollTop;
    const max = Math.max(0, track.scrollHeight - track.clientHeight);
    if (expectedTrackTop !== undefined && Math.abs(top - expectedTrackTop) <= 2) {
      expectedTrackTop = undefined;
      lastTrackTop = top;
      return;
    }
    expectedTrackTop = undefined;
    // 内容缩短时浏览器会把 scrollTop 钳位到新底部；这不是用户上滚，保持原来的跟随状态。
    const clampedToBottom = lastTrackTop > max && max - top <= 2;
    if (!clampedToBottom) followLatest = resolveUserScrollStick(lastTrackTop, top, max, followLatest);
    lastTrackTop = top;
  };

  createEffect(() => [tid(), timeMachineChangedSignal()] as const, ([threadId]) => {
    setContextMenu(null);
    if (!threadId) return;
    void refreshTimeMachineTimeline(threadId);
  });

  const timelineGraph = createMemo(() => {
    const checkpoints = timeline()?.checkpoints ?? [];
    const root: PromptTreeNode = {
      id: "__time_root__",
      checkpoint: null,
      previewCheckpoint: null,
      promptCount: 0,
      currentPromptIndex: null,
      branchPrompts: [],
      title: "会话开始",
      current: false,
      onCurrentPath: true,
      children: [],
    };
    const insertPath = (
      prompts: Array<{ id: number; text: string }>,
      checkpoint: TimeMachineCheckpoint | null,
      current: boolean,
    ): PromptTreeNode => {
      let parent = root;
      if (prompts.length === 0 && checkpoint) {
        root.checkpoint = checkpoint;
        root.previewCheckpoint = checkpoint;
      }
      prompts.forEach((prompt, index) => {
        const key = `${prompt.id}:${prompt.text}`;
        let node = parent.children.find((child) => child.id === `${parent.id}/${key}`);
        if (!node) {
          node = {
            id: `${parent.id}/${key}`,
            checkpoint: null,
            previewCheckpoint: checkpoint,
            promptCount: index + 1,
            currentPromptIndex: null,
            branchPrompts: prompts,
            title: prompt.text.trim() || `第 ${index + 1} 条提示词`,
            current: false,
            onCurrentPath: false,
            children: [],
          };
          parent.children.push(node);
        }
        if (!node.previewCheckpoint && checkpoint) node.previewCheckpoint = checkpoint;
        if (checkpoint && !current) node.branchPrompts = prompts;
        if (current) {
          node.onCurrentPath = true;
          node.currentPromptIndex = index;
          node.branchPrompts = prompts;
        }
        parent = node;
      });
      if (checkpoint && prompts.length > 0) parent.checkpoint = checkpoint;
      return parent;
    };
    for (const checkpoint of checkpoints) insertPath(checkpoint.prompts, checkpoint, false);
    const visiblePrompts = view.items().flatMap(item => item.type === "user" ? [{id:item.id,text:item.text}] : []);
    const full = olderPrompts();
    const prior = full?.id === tid() ? full.prompts : undefined;
    const visibleStart = prior?.findIndex(prompt => prompt.id === visiblePrompts[0]?.id) ?? -1;
    const currentPrompts = prior && view.canLoadNewerHistory() ? prior
      : prior && visibleStart >= 0 ? [...prior.slice(0,visibleStart),...visiblePrompts] : visiblePrompts;
    const currentEnd = insertPath(currentPrompts, null, true);
    currentEnd.current = true;

    const nodes: GraphNode[] = [];
    const edgeIds: Array<{ from: string; to: string }> = [];
    let maxPromptCount = currentPrompts.length;
    const sortedChildren = (node: PromptTreeNode) =>
      [...node.children].sort(
        (left, right) => Number(right.onCurrentPath) - Number(left.onCurrentPath),
      );
    const spineEndRow = (node: PromptTreeNode): number => {
      let end = node.promptCount;
      let cursor = node;
      for (;;) {
        const next = sortedChildren(cursor).find((child) => !child.onCurrentPath);
        if (!next) return end;
        end = next.promptCount;
        cursor = next;
      }
    };
    const laneIntervals: Array<Array<[number, number]>> = [[]];
    const forkLane = (node: PromptTreeNode): number => {
      const start = node.promptCount;
      const end = spineEndRow(node);
      for (let lane = 1; lane < laneIntervals.length; lane++) {
        if (laneIntervals[lane].every(([s, e]) => start > e + 1 || end < s - 1)) {
          laneIntervals[lane].push([start, end]);
          return lane;
        }
      }
      laneIntervals.push([[start, end]]);
      return laneIntervals.length - 1;
    };
    const place = (node: PromptTreeNode, lane: number) => {
      const nodeLane = node.onCurrentPath ? 0 : lane;
      maxPromptCount = Math.max(maxPromptCount, node.promptCount);
      nodes.push({ ...node, x: 18 + nodeLane * 26, y: 20 + (node.promptCount - 1) * 32 });

      let continuedBranch = false;
      for (const child of sortedChildren(node)) {
        edgeIds.push({ from: node.id, to: child.id });
        if (child.onCurrentPath) {
          place(child, 0);
        } else if (!node.onCurrentPath && !continuedBranch) {
          continuedBranch = true;
          place(child, nodeLane);
        } else {
          place(child, forkLane(child));
        }
      }
    };
    for (const node of sortedChildren(root)) place(node, node.onCurrentPath ? 0 : forkLane(node));

    const positions = new Map(nodes.map((node) => [node.id, node]));
    const nowY = 20 + Math.max(1, maxPromptCount) * 32;
    const laneCount = Math.max(1, laneIntervals.length);
    return {
      nodes,
      edges: edgeIds.flatMap((edge) => {
        const from = positions.get(edge.from);
        const to = positions.get(edge.to);
        return from && to ? [{ from, to, current: from.onCurrentPath && to.onCurrentPath }] : [];
      }),
      laneCount,
      width: 36 + (laneCount - 1) * 26,
      height: nowY + 28,
    };
  });

  // 打开/切换世界线时从最新节点开始；新回复或补载只有在用户未上滚时才继续吸底。
  let seenThreadId = "";
  let seenTimelineHeight = -1;
  createEffect(
    () => [props.threadId, timelineGraph().height] as const,
    ([threadId, height]) => {
      const previousHeight = seenTimelineHeight;
      const switched = threadId !== seenThreadId;
      seenThreadId = threadId;
      if (switched) {
        followLatest = true;
        lastTrackTop = 0;
        pinLatestTrack();
      } else if (height !== previousHeight && followLatest) {
        pinLatestTrack();
      }
      seenTimelineHeight = height;
    },
  );

  onSettled(() => {
    seenThreadId = props.threadId;
    seenTimelineHeight = timelineGraph().height;
    followLatest = true;
    lastTrackTop = 0;
    pinLatestTrack();
  });

  // 主动发送消息（含乐观上屏和编辑重发）总是回到最新，即使用户此前上滚看过历史；
  // 发送计数是全局的，仅当这次发送属于本面板的会话时才恢复吸底。
  createEffect(chatScrollToBottomSignal, (tick) => {
    if (tick === 0 || chatScrollToBottomThread() !== tid()) return;
    followLatest = true;
    pinLatestTrack();
  });

  onCleanup(() => {
    previewRequest++;
    if (previewTimer) clearTimeout(previewTimer);
    cancelAnimationFrame(pinFrame);
  });

  const switchPreview = (threadId: string, items: Item[] | null, checkpointId: string | null) => {
    if (previewTimer) clearTimeout(previewTimer);
    previewTimer = setTimeout(() => {
      setTimeMachinePreview(threadId, items && checkpointId ? { items, checkpointId } : null);
    }, 90);
  };

  const itemsThroughPrompt = (items: Item[], promptCount: number) => {
    if (promptCount <= 0) return [];
    let seen = 0;
    for (let index = 0; index < items.length; index++) {
      if (items[index].type !== "user") continue;
      seen++;
      if (seen > promptCount) return items.slice(0, index);
    }
    return items;
  };

  const previewGraphNode = async (node: GraphNode) => {
    const threadId = tid();
    if (!threadId || restoringCheckpoint()) return;
    if (node.onCurrentPath) {
      const request = ++previewRequest;
      try {
        const items = view.hasPartialHistory() ? (await api.getThread(threadId)).items
          : await ensureHistoryItems(itemsThroughPrompt(view.items(),node.promptCount).map(item => item.id),threadId).then(() => view.items());
        if (request !== previewRequest || tid() !== threadId) return;
        switchPreview(threadId,itemsThroughPrompt(items,node.promptCount),node.id);
      } catch { return; }
      return;
    }
    const checkpoint = node.previewCheckpoint;
    if (!checkpoint) return;
    const request = ++previewRequest;
    try {
      const result = await api.getTimeMachineCheckpointPreview(threadId, checkpoint.id);
      if (request === previewRequest && tid() === threadId) {
        switchPreview(threadId, itemsThroughPrompt(result.items as Item[], node.promptCount), node.id);
      }
    } catch {
      // ignore preview error
    }
  };

  const scrollToCurrentPrompt = (promptIndex: number,itemId?: number) => {
    const threadId = tid();
    previewRequest++;
    if (previewTimer) clearTimeout(previewTimer);
    setTimeMachineEditTarget(null);
    if (!preview()) {
      scrollTimeMachineToPrompt(threadId,promptIndex,itemId);
      return;
    }
    previewTimer = setTimeout(() => {
      clearTimeMachinePreview(threadId);
      requestAnimationFrame(() => {
        requestAnimationFrame(() => scrollTimeMachineToPrompt(threadId,promptIndex,itemId));
      });
    }, 90);
  };

  const returnToCurrentTimeline = () => {
    previewRequest++;
    if (previewTimer) clearTimeout(previewTimer);
    followLatest = true;
    pinLatestTrack();
    returnTimeMachineToNow(tid());
  };

  const contextPrompts = (node: GraphNode, mode: ContextDeleteMode, count = 0) => {
    const prompts = node.branchPrompts;
    const index = Math.max(0, Math.min(prompts.length - 1, node.promptCount - 1));
    if (mode === "to-start") return prompts.slice(0, index);
    if (mode === "up") return prompts.slice(Math.max(0, index - count), index);
    if (mode === "self") return prompts.slice(index, index + 1);
    if (mode === "down") return prompts.slice(index + 1, index + 1 + count);
    return prompts.slice(index + 1);
  };

  const startTimeNotes = async (skillName: string, agentKind: AgentKind, model: string) => {
    const threadId = tid();
    if (!threadId || restoringCheckpoint()) return;
    let timelineValue = timeline();
    if (!timelineValue) {
      timelineValue = await refreshTimeMachineTimeline(threadId);
    }
    if (!timelineValue || timelineValue.checkpoints.length === 0) {
      timelineValue = await api.createTimeMachineCheckpoint(threadId);
      setCachedTimeline(threadId, timelineValue);
    }
    const prepared = await api.getTimeMachineTrainingDigest(threadId);
    const meta = state.threads.find((t) => t.id === threadId);
    const cwd = meta?.cwd ?? view.cwd();
    const targetColId = columnOfTab(resolveRootId(threadId) ?? threadId)?.id ?? null;
    setShowTimeNotes(false);
    const createdId = await createThread(
      cwd,
      agentKind,
      model,
      view.mode(),
      "",
      false,
      false,
      "",
      "",
      undefined,
      undefined,
      targetColId,
    );
    await sendPromptTo(createdId, buildTimeNotesPrompt(skillName, prepared.digestPath, prepared.skillsDir), []);
  };

  const markOutcome = async (node: GraphNode, outcome: string | null) => {
    const checkpoint = node.checkpoint ?? node.previewCheckpoint;
    const threadId = tid();
    if (!checkpoint || !threadId) return;
    setContextMenu(null);
    try {
      const updated = await api.setTimeMachineCheckpointOutcome(threadId, checkpoint.id, outcome);
      setCachedTimeline(threadId, updated);
    } catch (error) {
      await message(String(error), { kind: "error" });
    }
  };

  const deleteContext = async (node: GraphNode, mode: ContextDeleteMode) => {
    let count = 0;
    if (mode === "up" || mode === "down") {
      const raw = window.prompt(mode === "up" ? "向上删除多少个节点？" : "向下删除多少个节点？", "1");
      if (raw === null) return;
      count = Number.parseInt(raw, 10);
      if (!Number.isFinite(count) || count <= 0) {
        await message("请输入大于 0 的整数", { kind: "error" });
        return;
      }
    }
    const prompts = contextPrompts(node, mode, count);
    setContextMenu(null);
    if (prompts.length === 0) return;
    if (!window.confirm(`确定删除 ${prompts.length} 个上下文节点？该操作会立即重组分支时间线，并使旧摘要失效。`)) {
      return;
    }
    let threadId = tid();
    if (!threadId || restoringCheckpoint()) return;
    setRestoringCheckpoint(node.id);
    try {
      if (!node.onCurrentPath && node.previewCheckpoint) {
        const restored = await api.restoreTimeMachineCheckpoint(threadId, node.previewCheckpoint.id);
        await refreshThreads();
        await openThread(restored.threadId);
        threadId = restored.threadId;
      }
      const result = await api.deleteTimeMachineContext(threadId, prompts);
      setCachedTimeline(threadId, result.timeline);
      clearTimeMachinePreview(threadId);
      await refreshThreads();
      await openThread(result.threadId);
    } catch (error) {
      await message(String(error), { kind: "error" });
    } finally {
      setRestoringCheckpoint(null);
    }
  };

  return (
    <div class="dock-timeline-panel" aria-label="会话与工作目录分支时间线">
      <div class="dock-timeline-toolbar">
        <span class="dock-timeline-title">分支时间线</span>
        <Show when={restoringCheckpoint()}>
          <span class="repo-time-toggle-label" role="status">跳转中…</span>
        </Show>
        <div class="dock-timeline-actions">
          <button
            type="button"
            class="dock-timeline-btn"
            aria-label="时光笔记"
            title="时光笔记：把这条会话的经验沉淀为一个 skill"
            disabled={!!restoringCheckpoint()}
            onClick={() => setShowTimeNotes(true)}
          >
            <IconPencil size={14} />
            <span>时光笔记</span>
          </button>
          <Show when={props.onClose}>
            <button
              type="button"
              class="dock-timeline-icon-btn"
              title="收起时间线"
              aria-label="收起时间线"
              onClick={() => props.onClose?.()}
            >
              <IconX size={14} />
            </button>
          </Show>
        </div>
      </div>

      <div ref={trackRef} class="dock-timeline-track" onScroll={onTrackScroll}>
        <div
          class="repo-time-graph"
          style={{ width: `${timelineGraph().width}px`, height: `${timelineGraph().height}px` }}
        >
          <svg class="repo-time-edges" width={timelineGraph().width} height={timelineGraph().height} aria-hidden="true">
            <For each={timelineGraph().edges}>
              {(edge) => (
                <path
                  class={{ current: edge.current }}
                  d={`M ${edge.from.x} ${edge.from.y} C ${edge.from.x} ${edge.from.y + 16}, ${edge.to.x} ${edge.to.y - 16}, ${edge.to.x} ${edge.to.y}`}
                />
              )}
            </For>
          </svg>
          <For each={timelineGraph().nodes}>
            {(node) => (
              <button
                type="button"
                class={["repo-time-node", {
                  active: node.current,
                  selected: node.id === timeline()?.currentCheckpointId,
                  previewing: node.id === preview()?.checkpointId,
                  restoring: node.id === restoringCheckpoint(),
                  "current-path": node.onCurrentPath,
                  "off-current-path": !node.onCurrentPath,
                  "outcome-success": (node.checkpoint ?? node.previewCheckpoint)?.outcome === "success",
                  "outcome-failure": (node.checkpoint ?? node.previewCheckpoint)?.outcome === "failure",
                }]}
                style={{ left: `${node.x}px`, top: `${node.y}px` }}
                title={node.title}
                disabled={!!restoringCheckpoint()}
                onClick={() => {
                  setContextMenu(null);
                  if (node.currentPromptIndex !== null) {
                    scrollToCurrentPrompt(node.currentPromptIndex,node.branchPrompts[node.currentPromptIndex]?.id);
                  } else if (node.previewCheckpoint) {
                    setTimeMachineEditTarget({
                      threadId: tid(),
                      checkpointId: node.previewCheckpoint.id,
                    });
                    void previewGraphNode(node);
                  }
                }}
                onContextMenu={(event) => {
                  event.preventDefault();
                  event.stopPropagation();
                  setContextMenu({ x: event.clientX, y: event.clientY, node });
                }}
              >
                <span class="repo-time-dot">{node.promptCount}</span>
              </button>
            )}
          </For>
          <button
            type="button"
            class={["repo-time-now", { active: !preview() }]}
            title="回到当前时间线的最新消息"
            onClick={returnToCurrentTimeline}
          >
            <span class="repo-time-now-pulse" />
            现在
          </button>
        </div>
      </div>

      <Show when={showTimeNotes()}>
        <TimeNotesModal
          defaultName={view.title().trim()}
          onConfirm={startTimeNotes}
          onClose={() => setShowTimeNotes(false)}
        />
      </Show>

      <Portal>
        <Show when={contextMenu()} keyed>
          {(menu) => (
            <div class="repo-time-context-backdrop" onMouseDown={() => setContextMenu(null)}>
              <div
                class="repo-time-context-menu"
                style={{
                  left: `${Math.max(8, Math.min(menu.x, window.innerWidth - 210))}px`,
                  top: `${Math.max(8, Math.min(menu.y, window.innerHeight - 250))}px`,
                }}
                onMouseDown={(event) => event.stopPropagation()}
              >
                <Show when={menu.node.checkpoint ?? menu.node.previewCheckpoint}>
                  <button onClick={() => void markOutcome(menu.node, "success")}>标记成功</button>
                  <button onClick={() => void markOutcome(menu.node, "failure")}>标记失败</button>
                  <Show when={(menu.node.checkpoint ?? menu.node.previewCheckpoint)?.outcome}>
                    <button onClick={() => void markOutcome(menu.node, null)}>清除结局标记</button>
                  </Show>
                  <div class="repo-time-context-hint">结局标记会作为时光笔记的提示</div>
                </Show>
                <button disabled={contextPrompts(menu.node, "to-start").length === 0} onClick={() => void deleteContext(menu.node, "to-start")}>删除到开始</button>
                <button disabled={contextPrompts(menu.node, "up", 1).length === 0} onClick={() => void deleteContext(menu.node, "up")}>向上删除 n 个</button>
                <button onClick={() => void deleteContext(menu.node, "self")}>删除自身</button>
                <button disabled={contextPrompts(menu.node, "down", 1).length === 0} onClick={() => void deleteContext(menu.node, "down")}>向下删除 N 个</button>
                <button disabled={contextPrompts(menu.node, "to-end").length === 0} onClick={() => void deleteContext(menu.node, "to-end")}>删除到结尾</button>
                <div class="repo-time-context-hint">除“删除自身”外均不包含当前节点</div>
              </div>
            </div>
          )}
        </Show>
      </Portal>
    </div>
  );
}
