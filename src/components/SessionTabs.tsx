import { createEffect, createMemo, createSignal, For, onCleanup, Show, untrack } from "solid-js";
import { state, closeThread, openNewSession, openThread, setView } from "../store";
import { threadBadgeInfo } from "../utils";
import type { ThreadMeta } from "../types";
import { IconChevron, IconFolder, IconPlus, IconSearch, IconX, IconTerminalKind } from "./icons";
import { SessionSearchModal } from "./SessionSearchModal";

const TABS_KEY = "fd:sessionTabs";
const GROUPS_KEY = "fd:sessionTabGroups";

function readIds(): string[] {
  try {
    const value = JSON.parse(localStorage.getItem(TABS_KEY) ?? "[]");
    return Array.isArray(value) ? value.filter((id): id is string => typeof id === "string") : [];
  } catch {
    return [];
  }
}

function readCollapsedGroups(): string[] {
  try {
    const value = JSON.parse(localStorage.getItem(GROUPS_KEY) ?? "[]");
    return Array.isArray(value) ? value.filter((id): id is string => typeof id === "string") : [];
  } catch {
    return [];
  }
}

function basename(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.at(-1) || path || "未命名项目";
}

function projectKey(thread: ThreadMeta): string {
  return thread.worktree?.repo || thread.cwd || "__scratch__";
}

function projectColor(key: string): string {
  let hash = 0;
  for (let i = 0; i < key.length; i += 1) hash = (hash * 31 + key.charCodeAt(i)) | 0;
  return `hsl(${Math.abs(hash) % 360} 62% 58%)`;
}

type SessionTabGroup = {
  key: string;
  name: string;
  color: string;
  tabs: ThreadMeta[];
};

/** Chrome 风格的会话标签栏。项目是分组，标签仍然对应单个 Nova 会话。 */
export function SessionTabs() {
  const [tabIds, setTabIds] = createSignal<string[]>(readIds());
  const [collapsedGroups, setCollapsedGroups] = createSignal<string[]>(readCollapsedGroups());
  const [searchOpen, setSearchOpen] = createSignal(false);

  const allThreads = createMemo(() => state.threads.filter((thread) =>
    !thread.experienceThread && !thread.employeeThread && !thread.subagent,
  ));

  const tabs = createMemo(() => {
    const byId = new Map(allThreads().map((thread) => [thread.id, thread]));
    return tabIds().map((id) => byId.get(id)).filter((thread): thread is ThreadMeta => !!thread);
  });

  const groups = createMemo<SessionTabGroup[]>(() => {
    const grouped = new Map<string, SessionTabGroup>();
    for (const thread of tabs()) {
      const key = projectKey(thread);
      let group = grouped.get(key);
      if (!group) {
        group = { key, name: basename(key), color: projectColor(key), tabs: [] };
        grouped.set(key, group);
      }
      group.tabs.push(thread);
    }
    return [...grouped.values()];
  });

  createEffect(() => [allThreads(), state.currentId] as const, ([threads, current]) => {
    const existing = untrack(tabIds);
    const valid = new Set(threads.map((thread) => thread.id));
    const next = existing.filter((id) => valid.has(id));
    if (current && valid.has(current) && !next.includes(current)) next.push(current);
    if (next.join("\u0000") !== existing.join("\u0000")) setTabIds(next);
  });

  createEffect(() => tabIds(), (ids) => {
    try { localStorage.setItem(TABS_KEY, JSON.stringify(ids)); } catch { /* storage is optional */ }
  });

  createEffect(() => collapsedGroups(), (groups) => {
    try { localStorage.setItem(GROUPS_KEY, JSON.stringify(groups)); } catch { /* storage is optional */ }
  });

  const activate = async (id: string) => {
    setView("home");
    await openThread(id);
  };

  const closeTab = async (id: string) => {
    const ids = tabIds();
    const index = ids.indexOf(id);
    const nextId = ids[index + 1] || ids[index - 1];
    setTabIds(ids.filter((item) => item !== id));
    if (state.currentId !== id) return;
    if (nextId && allThreads().some((thread) => thread.id === nextId)) await activate(nextId);
    else closeThread();
  };

  const toggleGroup = (key: string) => {
    setCollapsedGroups((items) => items.includes(key) ? items.filter((item) => item !== key) : [...items, key]);
  };

  const openSearchResult = async (id: string) => {
    setSearchOpen(false);
    await activate(id);
  };

  onCleanup(() => {
    try { localStorage.setItem(TABS_KEY, JSON.stringify(tabIds())); } catch { /* storage is optional */ }
  });

  return (
    <div class="session-tabs-shell" aria-label="会话标签页">
      <div class="session-tab-groups" role="tablist" aria-label="会话标签">
        <For each={groups()}>
          {(group) => {
            const collapsed = () => collapsedGroups().includes(group.key);
            return (
              <div class={"session-tab-group" + (collapsed() ? " collapsed" : "")} style={{ "--tab-group-color": group.color }}>
                <button
                  type="button"
                  class="session-tab-group-label"
                  title={`${group.key}\n${collapsed() ? "展开项目标签" : "折叠项目标签"}`}
                  onClick={() => toggleGroup(group.key)}
                >
                  <span class="session-tab-group-dot" />
                  <IconFolder size={11} />
                  <span>{group.name}</span>
                  <span class="session-tab-group-count">{group.tabs.length}</span>
                  <IconChevron size={11} open={!collapsed()} />
                </button>
                <Show when={!collapsed()}>
                  <For each={group.tabs}>
                    {(thread) => {
                      const badge = () => threadBadgeInfo(thread);
                      const active = () => state.currentId === thread.id;
                      const running = () => !!state.running[thread.id] || thread.running;
                      const unread = () => state.unreadTurns[thread.id] ?? thread.unreadTurns ?? 0;
                      return (
                        <div
                          class={"session-tab" + (active() ? " active" : "")}
                          role="tab"
                          aria-selected={active() ? "true" : "false"}
                          tabindex={active() ? 0 : -1}
                          title={`${thread.title || "未命名会话"}\n${thread.cwd}`}
                          onClick={() => void activate(thread.id)}
                          onKeyDown={(event) => {
                            if (event.key === "Enter" || event.key === " ") { event.preventDefault(); void activate(thread.id); }
                            if (event.key === "Delete") { event.preventDefault(); void closeTab(thread.id); }
                          }}
                        >
                          <span class={"session-tab-state" + (running() ? " running" : "") + (unread() > 0 ? " unread" : "")} />
                          <IconTerminalKind kind={badge().cliKind} size={12} />
                          <span class="session-tab-title">{thread.title || "未命名会话"}</span>
                          <Show when={thread.worktree?.branch}>
                            <span class="session-tab-branch">⎇ {thread.worktree!.branch}</span>
                          </Show>
                          <Show when={unread() > 0}><span class="session-tab-unread">{unread() > 9 ? "9+" : unread()}</span></Show>
                          <button type="button" class="session-tab-close" title="关闭标签" aria-label={`关闭 ${thread.title || "未命名会话"}`} onClick={(event) => { event.stopPropagation(); void closeTab(thread.id); }}>
                            <IconX size={11} />
                          </button>
                        </div>
                      );
                    }}
                  </For>
                </Show>
              </div>
            );
          }}
        </For>
      </div>
      <button type="button" class="session-tabs-action" title="新会话" aria-label="新会话" onClick={() => openNewSession()}><IconPlus size={14} /></button>
      <button type="button" class="session-tabs-action" title="搜索全部会话" aria-label="搜索全部会话" onClick={() => setSearchOpen(true)}><IconSearch size={14} /></button>
      <Show when={searchOpen()}>
        <SessionSearchModal onOpen={openSearchResult} onClose={() => setSearchOpen(false)} />
      </Show>
    </div>
  );
}
