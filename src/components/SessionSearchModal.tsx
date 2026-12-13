import { confirm } from "@tauri-apps/plugin-dialog";
import { createMemo, createSignal, For, onCleanup, Show, untrack } from "solid-js";
import type { JSX } from "@solidjs/web";
import { api } from "../ipc";
import {
  activeTabRootId,
  allSessionsInitialTab,
  chainMembersOf,
  closedTabIds,
  closeTab,
  isTabOpen,
  isTabPinned,
  orderedOpenTabIds,
  projectColor,
  projectKeyForThread,
  projectShortName,
  reopenLastClosedTab,
  stopThreadTask,
  threadChainStatus,
  togglePinTab,
  visibleThreadsList,
  type AllSessionsTab,
} from "../sessionTabsStore";
import { deleteThread, setSearchReveal, state } from "../store";
import type { ThreadMeta } from "../types";
import { threadBadgeInfo } from "../utils";
import {
  IconPin,
  IconSearch,
  IconStop,
  IconTrash,
  IconUndo,
  IconX,
  ThreadKindIcon,
} from "./icons";

type Result = Awaited<ReturnType<typeof api.searchThreads>>[number];

/** 把 text 中与 query 相同（忽略大小写）的片段包成 <mark>。 */
function highlight(text: string, query: string) {
  const needle = query.toLowerCase();
  const lower = text.toLowerCase();
  const out: JSX.Element[] = [];
  let i = 0;
  for (let at = needle ? lower.indexOf(needle) : -1; at >= 0; at = lower.indexOf(needle, i)) {
    out.push(text.slice(i, at), <mark>{text.slice(at, at + needle.length)}</mark>);
    i = at + needle.length;
  }
  out.push(text.slice(i));
  return out;
}

function fmtTime(ts: number): string {
  const d = new Date(ts);
  return d.toDateString() === new Date().toDateString()
    ? d.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" })
    : d.toLocaleDateString("zh-CN", { month: "2-digit", day: "2-digit" });
}

/** 全部会话管理器 + 全局全文搜索（Ctrl/Cmd+K）：支持按项目分组、按打开/运行/未读/最近关闭筛选，以及固定、关闭标签、停止任务、删除会话。 */
export function SessionSearchModal(props: { onOpen: (id: string) => Promise<void>; onClose: () => void }) {
  const [query, setQuery] = createSignal("");
  const [activeTab, setActiveTab] = createSignal<AllSessionsTab>(untrack(allSessionsInitialTab));
  const [results, setResults] = createSignal<Result[]>([]);
  const [searched, setSearched] = createSignal(false);
  let timer: number | undefined;
  let seq = 0;

  onCleanup(() => window.clearTimeout(timer));

  const visible = createMemo(() => visibleThreadsList(state.threads));
  const threadById = createMemo(() => new Map(visible().map((t) => [t.id, t])));
  const allRoots = createMemo(() => {
    const all = visible();
    const validIds = new Set(all.map((t) => t.id));
    return all
      .filter((t) => !t.parentThreadId || !validIds.has(t.parentThreadId))
      .sort((a, b) => b.updatedAt - a.updatedAt);
  });

  const openList = createMemo(() => {
    const map = threadById();
    return orderedOpenTabIds()
      .map((id) => map.get(id))
      .filter((t): t is ThreadMeta => !!t);
  });

  const runningList = createMemo(() =>
    allRoots().filter((t) => {
      const st = threadChainStatus(t.id);
      return st.running || st.waiting || st.queued > 0;
    }),
  );

  const unreadList = createMemo(() =>
    allRoots().filter((t) => {
      const st = threadChainStatus(t.id);
      return st.unread > 0 || st.waiting;
    }),
  );

  const closedList = createMemo(() => {
    const map = threadById();
    return closedTabIds()
      .map((id) => map.get(id))
      .filter((t): t is ThreadMeta => !!t && !isTabOpen(t.id));
  });

  const groupedByProject = createMemo(() => {
    const all = visible();
    const map = new Map<string, { key: string; name: string; color: string; threads: ThreadMeta[] }>();
    for (const t of allRoots()) {
      const key = projectKeyForThread(all, t);
      let g = map.get(key);
      if (!g) {
        g = { key, name: projectShortName(key), color: projectColor(key), threads: [] };
        map.set(key, g);
      }
      g.threads.push(t);
    }
    return [...map.values()];
  });

  const search = (value: string) => {
    setQuery(value);
    window.clearTimeout(timer);
    const current = ++seq;
    if (!value.trim()) {
      setResults([]);
      setSearched(false);
      return;
    }
    timer = window.setTimeout(() => {
      void api
        .searchThreads(value.trim())
        .catch(() => [])
        .then((hits) => {
          if (current !== seq) return;
          setResults(hits);
          setSearched(true);
        });
    }, 180);
  };

  const open = async (threadId: string, itemId?: number) => {
    const q = query().trim();
    props.onClose();
    await props.onOpen(threadId);
    setSearchReveal(itemId != null ? { threadId, itemId, query: q } : null);
  };

  const confirmDelete = async (thread: ThreadMeta) => {
    const members = chainMembersOf(visible(), thread.id);
    const childCount = Math.max(0, members.length - 1);
    const ok = await confirm(
      thread.terminalThread
        ? `删除终端会话「${thread.title || "未命名会话"}」？其中的终端进程将被结束。${childCount > 0 ? `\n\n该任务下的 ${childCount} 个阶段会话也会一起删除。` : ""}`
        : `删除会话「${thread.title || "未命名会话"}」？聊天记录将一并删除。${childCount > 0 ? `\n\n该任务下的 ${childCount} 个阶段会话也会一起删除。` : ""}`,
      { title: thread.terminalThread ? "删除终端会话" : "删除会话", kind: "warning" },
    );
    if (ok) await deleteThread(thread.id);
  };

  const renderSessionRow = (t: ThreadMeta, showProject: boolean) => {
    const pKey = () => projectKeyForThread(visible(), t);
    const pName = () => projectShortName(pKey());
    const pColor = () => projectColor(pKey());
    const st = () => threadChainStatus(t.id);
    const opened = () => isTabOpen(t.id);
    const pinned = () => isTabPinned(t.id);
    const active = () => activeTabRootId() === t.id;
    const badge = () => threadBadgeInfo(t);

    return (
      <div
        class={["session-search-recent", "session-manager-row", { active: active(), opened: opened() }]}
        role="button"
        tabindex={0}
        onClick={() => void open(t.id)}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            void open(t.id);
          }
        }}
      >
        <span class={`thread-agent ${badge().cls} session-manager-icon`} title={badge().title}>
          <ThreadKindIcon thread={t} size={13} />
        </span>

        <span class="session-search-recent-main">
          <span class="session-manager-title-line">
            <span class="session-search-title-text">{t.title || "未命名会话"}</span>
            <Show when={t.worktree?.branch}>
              <span class="session-manager-branch">⎇ {t.worktree!.branch}</span>
            </Show>
            <Show when={st().waiting}>
              <span class="session-manager-pill waiting">等待确认</span>
            </Show>
            <Show when={!st().waiting && st().running}>
              <span class="session-manager-pill running">运行中</span>
            </Show>
            <Show when={st().unread > 0}>
              <span class="session-manager-pill unread">{st().unread} 未读</span>
            </Show>
            <Show when={pinned()}>
              <span class="session-manager-pill pinned">已固定</span>
            </Show>
            <Show when={opened() && !pinned()}>
              <span class="session-manager-pill opened">已打开</span>
            </Show>
          </span>
          <Show when={showProject}>
            <span class="session-search-recent-cwd">
              <span class="session-manager-proj-dot" style={{ background: pColor() }} />
              {pName()} · {pKey()}
            </span>
          </Show>
        </span>

        <span class="session-search-count">{fmtTime(t.updatedAt)}</span>

        <div class="session-manager-actions" onClick={(e) => e.stopPropagation()}>
          <Show when={st().running}>
            <button
              type="button"
              class="session-manager-act danger"
              title="停止任务"
              onClick={() => void stopThreadTask(t.id)}
            >
              <IconStop size={12} />
            </button>
          </Show>
          <button
            type="button"
            class={["session-manager-act", { active: pinned() }]}
            title={pinned() ? "取消固定标签" : "固定到标签栏"}
            onClick={() => togglePinTab(t.id)}
          >
            <IconPin size={12} filled={pinned()} />
          </button>
          <Show when={opened()}>
            <button
              type="button"
              class="session-manager-act"
              title="关闭标签（保留会话）"
              onClick={() => void closeTab(t.id, { force: true })}
            >
              <IconX size={12} />
            </button>
          </Show>
          <button
            type="button"
            class="session-manager-act danger"
            title="删除会话"
            onClick={() => void confirmDelete(t)}
          >
            <IconTrash size={12} />
          </button>
        </div>
      </div>
    );
  };

  return (
    <div class="modal-backdrop" onMouseDown={(e) => e.target === e.currentTarget && props.onClose()}>
      <div class="modal session-search-modal" role="dialog" aria-label="全部会话管理器">
        <label class="session-search-input">
          <IconSearch size={15} />
          <input
            type="search"
            placeholder="搜索全部会话标题、提问和回复…（Esc 关闭）"
            value={query()}
            ref={(el) => queueMicrotask(() => el.focus())}
            onInput={(e) => search(e.currentTarget.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") props.onClose();
              const first = results()[0];
              if (e.key === "Enter" && !query().trim() && allRoots()[0]) void open(allRoots()[0].id);
              else if (e.key === "Enter" && first) void open(first.threadId, first.hits[0]?.itemId);
            }}
          />
          <button type="button" class="icon-btn" title="关闭" onClick={props.onClose}>
            <IconX size={15} />
          </button>
        </label>

        <Show when={!query().trim()}>
          <div class="session-manager-tabs" role="tablist">
            <button
              type="button"
              role="tab"
              class={["session-manager-tab", { active: activeTab() === "all" }]}
              onClick={() => setActiveTab("all")}
            >
              全部 ({allRoots().length})
            </button>
            <button
              type="button"
              role="tab"
              class={["session-manager-tab", { active: activeTab() === "open" }]}
              onClick={() => setActiveTab("open")}
            >
              已打开标签 ({openList().length})
            </button>
            <button
              type="button"
              role="tab"
              class={["session-manager-tab", { active: activeTab() === "running" }]}
              onClick={() => setActiveTab("running")}
            >
              运行中 ({runningList().length})
            </button>
            <button
              type="button"
              role="tab"
              class={["session-manager-tab", { active: activeTab() === "unread" }]}
              onClick={() => setActiveTab("unread")}
            >
              未读 ({unreadList().length})
            </button>
            <button
              type="button"
              role="tab"
              class={["session-manager-tab", { active: activeTab() === "closed" }]}
              onClick={() => setActiveTab("closed")}
            >
              最近关闭 ({closedList().length})
            </button>
          </div>
        </Show>

        <div class="session-search-results">
          <Show when={!query().trim()}>
            <Show when={activeTab() === "all"}>
              <For
                each={groupedByProject()}
                fallback={<div class="session-search-empty">暂无会话记录</div>}
              >
                {(group) => (
                  <div class="session-manager-group">
                    <div class="session-search-section session-manager-group-head" title={group.key}>
                      <span class="session-manager-proj-dot" style={{ background: group.color }} />
                      <span>{group.name}</span>
                      <span class="session-manager-group-path">{group.key}</span>
                      <span class="session-manager-group-count">{group.threads.length}</span>
                    </div>
                    <For each={group.threads}>{(t) => renderSessionRow(t, false)}</For>
                  </div>
                )}
              </For>
            </Show>

            <Show when={activeTab() === "open"}>
              <For
                each={openList()}
                fallback={<div class="session-search-empty">当前没有已打开的会话标签</div>}
              >
                {(t) => renderSessionRow(t, true)}
              </For>
            </Show>

            <Show when={activeTab() === "running"}>
              <For
                each={runningList()}
                fallback={<div class="session-search-empty">当前没有运行中或等待确认的会话</div>}
              >
                {(t) => renderSessionRow(t, true)}
              </For>
            </Show>

            <Show when={activeTab() === "unread"}>
              <For
                each={unreadList()}
                fallback={<div class="session-search-empty">没有未读会话</div>}
              >
                {(t) => renderSessionRow(t, true)}
              </For>
            </Show>

            <Show when={activeTab() === "closed"}>
              <Show when={closedList().length > 0}>
                <div class="session-manager-closed-bar">
                  <span>关闭标签不会删除会话或停止任务</span>
                  <button
                    type="button"
                    class="btn secondary small"
                    onClick={() => {
                      props.onClose();
                      void reopenLastClosedTab();
                    }}
                  >
                    <IconUndo size={12} />
                    恢复最近关闭 (Ctrl+Shift+T)
                  </button>
                </div>
              </Show>
              <For
                each={closedList()}
                fallback={<div class="session-search-empty">没有最近关闭的标签</div>}
              >
                {(t) => renderSessionRow(t, true)}
              </For>
            </Show>
          </Show>

          <Show when={!!query().trim()}>
            <For
              each={results()}
              fallback={
                <Show when={searched()}>
                  <div class="session-search-empty">没有匹配的会话</div>
                </Show>
              }
            >
              {(r) => {
                const meta = () => visible().find((t) => t.id === r.threadId);
                const title = () => meta()?.title || "未命名会话";
                return (
                  <div class="session-search-thread">
                    <button type="button" class="session-search-title" onClick={() => void open(r.threadId)}>
                      <Show when={meta()}>
                        {(m) => (
                          <span class={`thread-agent ${threadBadgeInfo(m()).cls}`} title={threadBadgeInfo(m()).title}>
                            <ThreadKindIcon thread={m()} size={12} />
                          </span>
                        )}
                      </Show>
                      <span class="session-search-title-text">
                        {r.titleHit ? highlight(title(), query().trim()) : title()}
                      </span>
                      <Show when={r.total > 0}>
                        <span class="session-search-count">{r.total} 处</span>
                      </Show>
                    </button>
                    <For each={r.hits}>
                      {(hit) => (
                        <button
                          type="button"
                          class="session-search-snippet"
                          onClick={() => void open(r.threadId, hit.itemId)}
                        >
                          {highlight(hit.snippet, query().trim())}
                        </button>
                      )}
                    </For>
                    <Show when={r.total > r.hits.length}>
                      <div class="session-search-more">还有 {r.total - r.hits.length} 处命中</div>
                    </Show>
                  </div>
                );
              }}
            </For>
          </Show>
        </div>
      </div>
    </div>
  );
}
