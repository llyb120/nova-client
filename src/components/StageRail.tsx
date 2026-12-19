import { MobileChatSheet } from "./MobileChatSheet";
import { useMobileDismiss } from "../starlink/mobileHistory";
import { confirm, message } from "@tauri-apps/plugin-dialog";
import { createMemo, createSignal, For, Show } from "solid-js";
import { Portal } from "@solidjs/web";
import { activateTab } from "../sessionTabsStore";
import {
  deleteThread,
  isSubagentThread,
  markThreadSwitchPointerDown,
  openThread,
  state,
} from "../store";
import type { ThreadMeta } from "../types";

export interface StageRailProps {
  threadId?: string | null;
  horizontal?: boolean;
  mobile?: boolean;
  columnId?: string;
}

export function StageRail(props: StageRailProps) {
  const activeThreadId = () => (props.threadId !== undefined ? props.threadId : state.currentId) ?? null;
  const isSubagent = () => isSubagentThread(activeThreadId());

  // 索引只依赖会话树；同链切换时根 id 不变，不重扫历史、不重建阶段列表。
  const stageIndex = createMemo(() => {
    const byId = new Map(state.threads.map((thread) => [thread.id, thread]));
    const children = new Map<string, ThreadMeta[]>();
    for (const thread of state.threads) {
      if (!thread.parentThreadId) continue;
      const siblings = children.get(thread.parentThreadId) ?? [];
      siblings.push(thread);
      children.set(thread.parentThreadId, siblings);
    }
    return { byId, children };
  });
  const stageRootId = createMemo(() => {
    const { byId } = stageIndex();
    let root = byId.get(activeThreadId() ?? "");
    if (!root) return null;
    const seen = new Set<string>([root.id]);
    while (root.parentThreadId) {
      const parent = byId.get(root.parentThreadId);
      if (!parent || seen.has(parent.id)) break;
      root = parent;
      seen.add(root.id);
    }
    return root.id;
  });
  const stageThreads = createMemo(() => {
    const { byId, children } = stageIndex();
    const root = byId.get(stageRootId() ?? "");
    if (!root) return [];
    const chain = [root];
    const seen = new Set<string>([root.id]);
    for (let i = 0; i < chain.length; i++) {
      for (const child of children.get(chain[i].id) ?? []) {
        if (seen.has(child.id)) continue;
        seen.add(child.id);
        chain.push(child);
      }
    }
    return chain.sort((a, b) => a.createdAt - b.createdAt);
  });
  /** 是否 Fire 事件链的会话标题（决定导航栏是否从第一个节点起就显示）。 */
  const isStageTitle = (title: string) => /^\[Fire\]/.test(title);
  const showStageRail = () => {
    const threads = stageThreads();
    // 链上有多个会话，或链本身就是 Fire 事件链（从第一个节点起就显示）。
    return threads.length > 1 || threads.some((thread) => thread.subagent || isStageTitle(thread.title));
  };
  const stageName = (thread: ThreadMeta) => {
    if (thread.subagent) return thread.title.replace(/^\[(?:Agent|分身)\]\s*/, "").trim() || "分身";
    const fireJudge = thread.title.match(/^\[Fire\]\s*判断\s+(\d+)/);
    if (fireJudge) return `判断 ${fireJudge[1]}`;
    const fireStage = thread.title.match(/^\[Fire\]\s*阶段\s+(\d+)/);
    if (fireStage) return `阶段 ${fireStage[1]}`;
    if (/^\[Fire\]/.test(thread.title)) return "目标";
    // 普通 /stage 会话显示自己的会话名，不再显示泛化的「事件」。
    if (thread.stageSourceThreadId) return thread.title.replace(/^\[Stage\]\s*/, "").trim() || "Stage";
    // Fire 事件链的起点会话显示为「目标」。
    if (!thread.parentThreadId && stageThreads().some((t) => isStageTitle(t.title))) return "目标";
    return thread.title || "会话";
  };
  // 链上其它 stage 的未读轮次数：当前打开的 stage 在 openThread 时已清零，不会再显示角标。
  const stageUnread = (thread: ThreadMeta) =>
    thread.id === activeThreadId() ? 0 : (state.unreadTurns[thread.id] ?? 0);
  // 点击即高亮：先让导航栏绘制一帧，再做耗时的会话切换，避免点击后“没反应”的卡顿观感。
  const [pendingStageId, setPendingStageId] = createSignal<string | null>(null);
  const jumpToStage = async (threadId: string) => {
    // 每个 stage 都是独立会话；切换 stage 只切换会话，不再拼接 transcript。
    if (threadId === activeThreadId()) return;
    setPendingStageId(threadId);
    await new Promise<void>((resolve) => requestAnimationFrame(() => setTimeout(resolve, 0)));
    try {
      if (props.columnId) {
        await activateTab(threadId, { exactThread: true, columnId: props.columnId });
      } else {
        await openThread(threadId);
      }
    } finally {
      setPendingStageId(null);
    }
  };
  const [stageContextMenu, setStageContextMenu] = createSignal<{
    x: number;
    y: number;
    thread: ThreadMeta;
  } | null>(null);
  const deleteStageEvent = async (thread: ThreadMeta) => {
    setStageContextMenu(null);
    if (thread.subagent) return;
    const descendants = new Set([thread.id]);
    let changed = true;
    while (changed) {
      changed = false;
      for (const candidate of stageThreads()) {
        if (candidate.parentThreadId && descendants.has(candidate.parentThreadId) && !descendants.has(candidate.id)) {
          descendants.add(candidate.id);
          changed = true;
        }
      }
    }
    const followingCount = descendants.size - 1;
    const ok = await confirm(
      thread.terminalThread
        ? `删除终端会话「${stageName(thread)}」？其中的终端进程将被结束。${followingCount > 0 ? `\n\n其后的 ${followingCount} 个阶段会话也会一起删除。` : ""}`
        : `删除事件「${stageName(thread)}」？聊天记录将一并删除。${followingCount > 0 ? `\n\n其后的 ${followingCount} 个事件也会一起删除。` : ""}`,
      { title: thread.terminalThread ? "删除终端会话" : "删除事件", kind: "warning" },
    );
    if (!ok) return;
    try {
      await deleteThread(thread.id);
    } catch (error) {
      await message(String(error), { kind: "error" });
    }
  };

  const [open, setOpen] = createSignal(false);
  useMobileDismiss(() => !!props.mobile && !!stageContextMenu(), () => setStageContextMenu(null));
  const rail = () => (
    <aside class={["stage-rail", { horizontal: !!props.horizontal }]} aria-label="会话阶段导航">
      <div class="stage-rail-count">
        {stageThreads().length} {stageThreads().some((t) => isStageTitle(t.title)) ? "个节点" : "个事件"}
      </div>
      <For each={stageThreads()}>
        {(thread, index) => (
          <button
            type="button"
            class={[
              "stage-rail-item",
              {
                active: thread.id === (pendingStageId() ?? activeThreadId()),
                running: !!state.running[thread.id],
                unread: stageUnread(thread) > 0,
                subagent: thread.subagent,
              },
            ]}
            title={thread.title}
            onPointerDown={() => markThreadSwitchPointerDown()}
            onClick={() => {
              setStageContextMenu(null);
              setOpen(false);
              void jumpToStage(thread.id);
            }}
            onContextMenu={(event) => {
              event.preventDefault();
              event.stopPropagation();
              if (!isSubagent() && !thread.subagent) {
                setStageContextMenu({ x: event.clientX, y: event.clientY, thread });
              }
            }}
          >
            <span>{stageName(thread)}</span>
            <small>{thread.subagent ? `分身 · 并行${state.running[thread.id] ? " · 执行中" : ""}` : index() + 1}</small>
            <Show when={stageUnread(thread) > 0}>
              <span class="thread-unread-badge">{stageUnread(thread) > 9 ? "9+" : stageUnread(thread)}</span>
            </Show>
          </button>
        )}
      </For>
    </aside>
  );
  return (
    <>
      <Show when={showStageRail()}>
        <Show when={props.mobile} fallback={rail()}>
          <button type="button" class="mobile-stage-trigger" aria-haspopup="dialog"
            aria-expanded={open() ? "true" : "false"} onClick={() => setOpen(true)}>
            阶段 <span>{stageThreads().length}</span>
          </button>
          <Show when={open()}>
            <MobileChatSheet title="会话阶段" onClose={() => setOpen(false)}>{rail()}</MobileChatSheet>
          </Show>
        </Show>
      </Show>
      <Portal>
        <Show when={!isSubagent() && stageContextMenu()} keyed>
          {(menu) => (
            <div class="repo-time-context-backdrop" onMouseDown={() => setStageContextMenu(null)}>
              <div
                class="repo-time-context-menu"
                style={{
                  left: `${Math.max(8, Math.min(menu.x, window.innerWidth - 210))}px`,
                  top: `${Math.max(8, Math.min(menu.y, window.innerHeight - 80))}px`,
                }}
                onMouseDown={(event) => event.stopPropagation()}
              >
                <button onClick={() => void deleteStageEvent(menu.thread)}>
                  {menu.thread.terminalThread ? "删除终端会话" : "删除事件"}
                </button>
              </div>
            </div>
          )}
        </Show>
      </Portal>
    </>
  );
}
