import { createMemo, createSignal, For, onSettled, Show } from "solid-js";
import {
  activateTab,
  activeTabRootId,
  chainMembersOf,
  formatElapsedDuration,
  projectColor,
  projectKeyForThread,
  projectShortName,
  stopThreadTask,
  threadChainStatus,
  visibleThreadsList,
} from "../sessionTabsStore";
import { openNextUnreadThread, setUnreadTurns, state } from "../store";
import type { ThreadMeta } from "../types";
import {
  IconActivity,
  IconAlertCircle,
  IconCheck,
  IconClock,
  IconStop,
  ThreadKindIcon,
} from "./icons";

interface ActivityEntry {
  root: ThreadMeta;
  projectName: string;
  projectKey: string;
  projectColor: string;
  running: boolean;
  waiting: boolean;
  error: boolean;
  unread: number;
  queued: number;
  phaseLabel: string;
  runningSince: number | null;
  jumpTargetId: string;
  priority: number;
}

function fmtRelativeTime(ts: number, now: number): string {
  const diffSec = Math.max(0, Math.floor((now - ts) / 1000));
  if (diffSec < 60) return "刚刚";
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)} 分钟前`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)} 小时前`;
  return new Date(ts).toLocaleDateString("zh-CN", { month: "2-digit", day: "2-digit" });
}

/** 左侧「活动任务」临时面板：集中管理所有后台运行中、等待确认、排队与未读结果的会话。 */
export function ActivityPanel() {
  const [now, setNow] = createSignal(Date.now());
  const [filter, setFilter] = createSignal<"all" | "running" | "unread">("all");

  // 面板打开期间每秒刷新一次运行耗时。
  onSettled(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  });

  const visible = createMemo(() => visibleThreadsList(state.threads));

  const entries = createMemo<ActivityEntry[]>(() => {
    const all = visible();
    const validIds = new Set(all.map((t) => t.id));
    const roots = all.filter((t) => !t.parentThreadId || !validIds.has(t.parentThreadId));
    const list: ActivityEntry[] = [];

    for (const root of roots) {
      const st = threadChainStatus(root.id);
      if (!st.running && !st.waiting && !st.error && st.queued === 0 && st.unread === 0) {
        continue;
      }
      const pKey = projectKeyForThread(all, root);
      const priority = st.waiting
        ? 0
        : st.error
          ? 1
          : st.running
            ? 2
            : st.queued > 0
              ? 3
              : 4;
      const unreadMember = st.members.find((m) => (state.unreadTurns[m.id] ?? 0) > 0);
      const jumpTargetId = st.activeStageThread?.id ?? unreadMember?.id ?? root.id;
      list.push({
        root,
        projectName: projectShortName(pKey),
        projectKey: pKey,
        projectColor: projectColor(pKey),
        running: st.running,
        waiting: st.waiting,
        error: st.error,
        unread: st.unread,
        queued: st.queued,
        phaseLabel: st.phaseLabel,
        runningSince: st.runningSince,
        jumpTargetId,
        priority,
      });
    }

    list.sort(
      (a, b) =>
        a.priority - b.priority ||
        (b.runningSince ?? b.root.updatedAt) - (a.runningSince ?? a.root.updatedAt),
    );
    return list;
  });

  const filteredEntries = createMemo(() => {
    const mode = filter();
    if (mode === "running") return entries().filter((e) => e.running || e.waiting || e.queued > 0);
    if (mode === "unread") return entries().filter((e) => e.unread > 0 || e.waiting || e.error);
    return entries();
  });

  const stats = createMemo(() => {
    const list = entries();
    return {
      running: list.filter((e) => e.running).length,
      waiting: list.filter((e) => e.waiting).length,
      unread: list.reduce((sum, e) => sum + e.unread, 0),
      queued: list.reduce((sum, e) => sum + e.queued, 0),
    };
  });

  const clearChainUnread = (rootId: string) => {
    const members = chainMembersOf(visible(), rootId);
    for (const m of members) {
      if ((state.unreadTurns[m.id] ?? 0) > 0) {
        setUnreadTurns(m.id, 0);
      }
    }
  };

  return (
    <div class="rail-panel-body activity-panel">
      <div class="activity-panel-summary">
        <div class="activity-stat-chip running">
          <span>运行中</span>
          <strong>{stats().running}</strong>
        </div>
        <div class="activity-stat-chip waiting">
          <span>待确认</span>
          <strong>{stats().waiting}</strong>
        </div>
        <div class="activity-stat-chip unread">
          <span>未读</span>
          <strong>{stats().unread}</strong>
        </div>
        <Show when={stats().running > 0 || stats().unread > 0}>
          <button
            type="button"
            class="activity-next-btn"
            title="跳到下一条未读或运行中的会话"
            onClick={() => void openNextUnreadThread()}
          >
            下一条 →
          </button>
        </Show>
      </div>

      <div class="rail-panel-filter-row">
        <button
          type="button"
          class={["rail-filter-pill", { active: filter() === "all" }]}
          onClick={() => setFilter("all")}
        >
          全部 ({entries().length})
        </button>
        <button
          type="button"
          class={["rail-filter-pill", { active: filter() === "running" }]}
          onClick={() => setFilter("running")}
        >
          运行/排队 ({entries().filter((e) => e.running || e.waiting || e.queued > 0).length})
        </button>
        <button
          type="button"
          class={["rail-filter-pill", { active: filter() === "unread" }]}
          onClick={() => setFilter("unread")}
        >
          未读/待处理 ({entries().filter((e) => e.unread > 0 || e.waiting || e.error).length})
        </button>
      </div>

      <div class="rail-panel-scroll">
        <Show
          when={filteredEntries().length > 0}
          fallback={
            <div class="rail-panel-empty">
              <IconActivity size={20} />
              <span>当前没有后台运行、等待确认或未读的任务</span>
            </div>
          }
        >
          <div class="activity-panel-list">
            <For each={filteredEntries()}>
              {(entry) => {
                const isActive = () => activeTabRootId() === entry.root.id;
                const elapsed = () =>
                  entry.running && entry.runningSince
                    ? formatElapsedDuration(entry.runningSince, now())
                    : fmtRelativeTime(entry.root.updatedAt, now());
                return (
                  <div
                    class={[
                      "activity-item",
                      {
                        active: isActive(),
                        running: entry.running,
                        waiting: entry.waiting,
                        error: entry.error,
                      },
                    ]}
                  >
                    <div
                      data-folder-nav-item="true"
                      class="activity-item-main"
                      role="button"
                      tabindex={0}
                      onClick={() => void activateTab(entry.jumpTargetId, { exactThread: true, closeOverlay: true })}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          void activateTab(entry.jumpTargetId, { exactThread: true, closeOverlay: true });
                        }
                      }}
                    >
                      <div class="activity-item-top">
                        <span class="activity-item-proj" style={{ "--tab-project-color": entry.projectColor }} title={entry.projectKey}>
                          <span class="activity-item-proj-dot" />
                          {entry.projectName}
                        </span>
                        <span class="activity-item-time">
                          <IconClock size={10} />
                          {elapsed()}
                        </span>
                      </div>

                      <div class="activity-item-title-row">
                        <ThreadKindIcon thread={entry.root} size={13} />
                        <span class="activity-item-title">{entry.root.title || "未命名会话"}</span>
                      </div>

                      <div class="activity-item-meta">
                        <span
                          class={[
                            "activity-phase-tag",
                            {
                              running: entry.running,
                              waiting: entry.waiting,
                              error: entry.error,
                            },
                          ]}
                        >
                          <Show when={entry.error}>
                            <IconAlertCircle size={10} />
                          </Show>
                          {entry.phaseLabel}
                        </span>
                        <Show when={entry.queued > 0}>
                          <span class="activity-meta-pill queued">排队 {entry.queued}</span>
                        </Show>
                        <Show when={entry.unread > 0}>
                          <span class="activity-meta-pill unread">未读 {entry.unread}</span>
                        </Show>
                      </div>
                    </div>

                    <div class="activity-item-actions">
                      <button
                        type="button"
                        class="activity-act-btn"
                        onClick={() => void activateTab(entry.jumpTargetId, { exactThread: true, closeOverlay: true })}
                      >
                        跳转
                      </button>
                      <Show when={entry.running}>
                        <button
                          type="button"
                          class="activity-act-btn danger"
                          title="停止任务"
                          onClick={() => void stopThreadTask(entry.root.id)}
                        >
                          <IconStop size={11} />
                          停止
                        </button>
                      </Show>
                      <Show when={!entry.running && entry.unread > 0}>
                        <button
                          type="button"
                          class="activity-act-btn"
                          title="标记已读"
                          onClick={() => clearChainUnread(entry.root.id)}
                        >
                          <IconCheck size={11} />
                          已读
                        </button>
                      </Show>
                    </div>
                  </div>
                );
              }}
            </For>
          </div>
        </Show>
      </div>
    </div>
  );
}
