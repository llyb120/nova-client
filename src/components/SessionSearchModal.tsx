import { isMobileViewport, isTouchDevice, setMobileTabMenu } from "../responsive";
import { confirm, message } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show, untrack } from "solid-js";
import type { JSX } from "@solidjs/web";
import { api } from "../ipc";
import { hostWindowTabs, hostWindowTabsNotice, refreshHostWindowTabs, hostTabSession } from "../starlink/windowTabs";
import {
  activeTabRootId,
  allSessionsFocusAt,
  allSessionsInitialTab,
  allSessionsProjectFilter,
  canAddNewColumn,
  canSplitTabToNewColumn,
  chainMembersOf,
  closedTabIds,
  closeTab,
  columnOfTab,
  focusedColumnId,
  hostTabThread,
  isTabOpen,
  isTabPinned,
  openTabIds,
  projectColor,
  projectKeyForThread,
  projectShortName,
  reopenLastClosedTab,
  setAllSessionsProjectFilter,
  splitColumn,
  stopThreadTask,
  threadChainStatus,
  togglePinTab,
  visibleThreadsList,
  type AllSessionsTab,
} from "../sessionTabsStore";
import { setSidebarLayout, sidebarLayout } from "../sidebarLayout";
import { closeThread, deleteThread, setSearchReveal, setState, state } from "../store";
import type { ThreadMeta } from "../types";
import { threadBadgeInfo } from "../utils";
import {
  IconChevron,
  IconMoreHorizontal,
  IconPin,
  IconSearch,
  IconSplitRight,
  IconStar,
  IconStop,
  IconTrash,
  IconUndo,
  IconX,
  ThreadKindIcon,
} from "./icons";

const PROJECT_RECENT_LIMIT = 5;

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

/** 全部会话管理器 + 全局全文搜索（Ctrl/Cmd+K）：支持按项目分组、按收藏/打开/运行/未读/最近关闭筛选，以及收藏、固定、关闭标签、停止任务、删除会话。 */
export function SessionSearchModal(props: { onOpen: (id: string) => Promise<void>; onClose: () => void }) {
  const [query, setQuery] = createSignal("");
  const [closing, setClosing] = createSignal(false);
  const [manageMode, setManageMode] = createSignal(false);
  let disposed = false;
  const [activeTab, setActiveTab] = createSignal<AllSessionsTab>(untrack(allSessionsInitialTab));
  const [results, setResults] = createSignal<Result[]>([]);
  const [searched, setSearched] = createSignal(false);
  const [expandedGroups, setExpandedGroups] = createSignal<Set<string>>(new Set());
  let timer: number | undefined;
  let seq = 0;

  onCleanup(() => { disposed = true; window.clearTimeout(timer); });

  const visible = createMemo(() => visibleThreadsList(state.threads));
  const threadById = createMemo(() => new Map(visible().map((t) => [t.id, t])));
  const allRoots = createMemo(() => {
    const all = visible();
    const validIds = new Set(all.map((t) => t.id));
    const projFilter = allSessionsProjectFilter();
    return all
      .filter((t) => {
        if (t.parentThreadId && validIds.has(t.parentThreadId)) return false;
        if (projFilter && projectKeyForThread(all, t) !== projFilter) return false;
        return true;
      })
      .sort((a, b) => b.updatedAt - a.updatedAt);
  });

  const filteredResults = createMemo(() => {
    const projFilter = allSessionsProjectFilter();
    const list = results();
    if (!projFilter) return list;
    const all = visible();
    const map = threadById();
    return list.filter((r) => {
      const t = map.get(r.threadId);
      return t ? projectKeyForThread(all, t) === projFilter : false;
    });
  });

  // ===== 搜索弹窗键盘上下键选择（↑/↓ 移动高亮，Enter 直接打开选中会话或命中片段，Esc 关闭） =====
  let modalRef: HTMLDivElement | undefined;
  let resultsRef: HTMLDivElement | undefined;
  let inputRef: HTMLInputElement | undefined;
  let selectedNavEl: HTMLElement | null = null;
  let navSyncScheduled = false;

  const getNavItems = (): HTMLElement[] =>
    resultsRef ? Array.from(resultsRef.querySelectorAll<HTMLElement>("[data-search-nav-item]")) : [];

  const clearNavSelection = () => {
    if (selectedNavEl) {
      selectedNavEl.classList.remove("kbd-selected");
      selectedNavEl.removeAttribute("data-kbd-selected");
      selectedNavEl = null;
    }
  };

  const selectNavElement = (el: HTMLElement | null, scroll = false) => {
    if (selectedNavEl && selectedNavEl !== el) {
      selectedNavEl.classList.remove("kbd-selected");
      selectedNavEl.removeAttribute("data-kbd-selected");
    }
    selectedNavEl = el;
    if (el) {
      el.classList.add("kbd-selected");
      el.setAttribute("data-kbd-selected", "true");
      if (scroll) el.scrollIntoView({ block: "nearest" });
    }
  };

  const syncNavSelection = (resetToFirst = false) => {
    const items = getNavItems();
    if (items.length === 0) {
      clearNavSelection();
      return;
    }
    if (!resetToFirst && selectedNavEl && selectedNavEl.isConnected && items.includes(selectedNavEl)) {
      selectNavElement(selectedNavEl, false);
      return;
    }
    const current = items.find(el => el.getAttribute("aria-current") === "true");
    selectNavElement(current ?? items[0], !!current);
  };

  const scheduleNavSync = (resetToFirst = false) => {
    if (resetToFirst) {
      navSyncScheduled = false;
      queueMicrotask(() => syncNavSelection(true));
      return;
    }
    if (navSyncScheduled) return;
    navSyncScheduled = true;
    queueMicrotask(() => {
      navSyncScheduled = false;
      syncNavSelection(false);
    });
  };

  const moveNavSelection = (delta: 1 | -1) => {
    const items = getNavItems();
    if (items.length === 0) {
      clearNavSelection();
      return;
    }
    const curIdx = selectedNavEl ? items.indexOf(selectedNavEl) : -1;
    const nextIdx =
      curIdx < 0
        ? delta > 0
          ? 0
          : items.length - 1
        : (curIdx + delta + items.length) % items.length;
    selectNavElement(items[nextIdx], true);
  };

  let focusRafId = 0;
  let pendingWindowFocus: (() => void) | null = null;

  const cancelPendingFocus = () => {
    if (focusRafId) {
      cancelAnimationFrame(focusRafId);
      focusRafId = 0;
    }
    if (pendingWindowFocus) {
      window.removeEventListener("focus", pendingWindowFocus);
      pendingWindowFocus = null;
    }
  };

  const scheduleInputFocus = () => {
    if (isTouchDevice()) return;
    cancelPendingFocus();
    const apply = () => {
      if (!inputRef || !inputRef.isConnected) return;
      inputRef.focus({ preventScroll: true });
      if (inputRef.value) inputRef.select();
    };
    apply();
    focusRafId = requestAnimationFrame(() => {
      focusRafId = 0;
      apply();
    });
    if (!document.hasFocus()) {
      pendingWindowFocus = () => {
        cancelPendingFocus();
        apply();
      };
      window.addEventListener("focus", pendingWindowFocus, { once: true });
    }
  };

  // 从后台经全局 Alt+Alt 唤醒时，即使弹窗已处于打开状态也确保切回目标页签并聚焦搜索框
  createEffect(
    () => allSessionsFocusAt(),
    (at) => {
      if (at <= 0) return;
      setActiveTab(untrack(allSessionsInitialTab));
      scheduleInputFocus();
    },
  );

  // 切换页签、筛选项目或搜索结果更新后自动回到第一项高亮
  createEffect(
    () => [activeTab(), query().trim(), allSessionsProjectFilter(), filteredResults().length] as const,
    () => {
      scheduleNavSync(true);
    },
  );

  // 移动端切换页签、输入搜索或切回桌面视口时退出管理模式，确保默认仅用于安全切换标签。
  createEffect(
    () => [isMobileViewport(), activeTab(), !!query().trim()] as const,
    () => {
      setManageMode(false);
    },
  );

  onSettled(() => {
    scheduleInputFocus();
    syncNavSelection(true);
    const observer = resultsRef
      ? new MutationObserver(() => scheduleNavSync(false))
      : undefined;
    if (observer && resultsRef) {
      observer.observe(resultsRef, { childList: true, subtree: true });
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.isComposing || document.querySelector(".web-dialog-modal")) return;
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        props.onClose();
        return;
      }
      if (e.ctrlKey || e.metaKey || e.altKey) return;
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        const items = getNavItems();
        if (items.length === 0) return;
        e.preventDefault();
        e.stopPropagation();
        moveNavSelection(e.key === "ArrowDown" ? 1 : -1);
        return;
      }
      if (e.key === "Enter" && !e.shiftKey) {
        const activeEl = document.activeElement as HTMLElement | null;
        if (
          activeEl &&
          modalRef?.contains(activeEl) &&
          activeEl.tagName === "BUTTON" &&
          !activeEl.hasAttribute("data-search-nav-item")
        ) {
          return;
        }
        const target =
          selectedNavEl && selectedNavEl.isConnected
            ? selectedNavEl
            : getNavItems()[0] ?? null;
        if (!target) return;
        e.preventDefault();
        e.stopPropagation();
        target.click();
      }
    };
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      cancelPendingFocus();
      observer?.disconnect();
      document.removeEventListener("keydown", onKeyDown, true);
      clearNavSelection();
    };
  });

  const isChainStarred = (rootId: string) =>
    chainMembersOf(visible(), rootId).some((m) => !!m.starred);

  const starredList = createMemo(() => allRoots().filter((t) => isChainStarred(t.id)));

  const openList = createMemo(() => {
    const all = visible();
    const map = threadById();
    const projFilter = allSessionsProjectFilter();
    return openTabIds()
      .map((id) => map.get(id))
      .filter((t): t is ThreadMeta => !!t && (!projFilter || projectKeyForThread(all, t) === projFilter));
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
    const all = visible();
    const map = threadById();
    const projFilter = allSessionsProjectFilter();
    return closedTabIds()
      .map((id) => map.get(id))
      .filter((t): t is ThreadMeta => !!t && !isTabOpen(t.id) && (!projFilter || projectKeyForThread(all, t) === projFilter));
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

  // 多目录时收紧每个项目默认仅展示最近 5 条，并支持按项目折叠/展开（复用 collapsedProjects 持久化）
  const isMultiProject = createMemo(() => groupedByProject().length > 1);
  const isProjectCollapsed = (key: string) =>
    !allSessionsProjectFilter() && sidebarLayout.collapsedProjects.includes(key);
  const focusSearch = () => {
    if (!isTouchDevice()) inputRef?.focus({ preventScroll: true });
  };
  const toggleProjectCollapse = (key: string) => {
    const paths = sidebarLayout.collapsedProjects;
    setSidebarLayout({
      collapsedProjects: paths.includes(key) ? paths.filter((p) => p !== key) : [...paths, key],
    });
    focusSearch();
  };
  const toggleGroupExpand = (key: string) => {
    setExpandedGroups((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
    focusSearch();
  };
  const allProjectsCollapsed = createMemo(() => {
    const groups = groupedByProject();
    return groups.length > 1 && groups.every((g) => sidebarLayout.collapsedProjects.includes(g.key));
  });
  const toggleAllProjectsCollapsed = () => {
    const groupKeys = groupedByProject().map((g) => g.key);
    const groupSet = new Set(groupKeys);
    if (allProjectsCollapsed()) {
      setSidebarLayout({
        collapsedProjects: sidebarLayout.collapsedProjects.filter((p) => !groupSet.has(p)),
      });
    } else {
      const merged = new Set([...sidebarLayout.collapsedProjects, ...groupKeys]);
      setSidebarLayout({ collapsedProjects: [...merged] });
    }
    focusSearch();
  };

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

  const toggleStar = async (thread: ThreadMeta) => {
    if (thread.roamingRole || thread.subagent) return;
    const members = chainMembersOf(visible(), thread.id);
    const starredMembers = members.filter((m) => !!m.starred);
    const nextStarred = starredMembers.length === 0;
    const targets = nextStarred ? [thread] : starredMembers;
    const targetIds = new Set(targets.map((m) => m.id));
    setState((s) => {
      for (const item of s.threads) {
        if (targetIds.has(item.id)) item.starred = nextStarred;
      }
    });
    try {
      await Promise.all(targets.map((m) => api.setThreadStarred(m.id, nextStarred)));
    } catch (err) {
      setState((s) => {
        for (const item of s.threads) {
          if (targetIds.has(item.id)) item.starred = !nextStarred;
        }
      });
      void message(String(err), { kind: "error" });
    }
  };

  const confirmStop = async (thread: ThreadMeta) => {
    if (isMobileViewport()) {
      const ok = await confirm(
        `停止会话「${thread.title || "未命名会话"}」当前正在执行的任务？`,
        { title: "停止任务", kind: "warning", okLabel: "停止任务", cancelLabel: "取消" },
      );
      if (!ok || disposed) return;
    }
    await stopThreadTask(thread.id);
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

  const closeMobileTab = async (id: string) => {
    if (closing()) return;
    setClosing(true);
    try {
      await closeTab(id, { force: true, cancelled: () => disposed });
    } finally {
      setClosing(false);
    }
  };

  const showMobileManageBar = createMemo(() => {
    if (!isMobileViewport() || query().trim()) return false;
    switch (activeTab()) {
      case "open":
        return openList().length > 0 && (!hostWindowTabs() || hostWindowTabs()?.canClose === true);
      case "all":
        return allRoots().length > 0;
      case "starred":
        return starredList().length > 0;
      case "running":
        return runningList().length > 0;
      case "unread":
        return unreadList().length > 0;
      case "closed":
        return closedList().length > 0;
      default:
        return false;
    }
  });

  // 使用分屏的实际活动线程，避免点回正在查看的子阶段时跳到根会话。
  const mobileOpenRow = (t: ThreadMeta) => {
    const owner = () => columnOfTab(t.id);
    const target = () => hostTabThread(t.id) ?? (owner()?.activeTabId === t.id ? owner()?.activeThreadId ?? t.id : t.id);
    const current = () => state.view === "home" && (hostWindowTabs() ? state.currentId === target() : activeTabRootId() === t.id);
    const project = () => projectKeyForThread(visible(), t);
    const status = createMemo(() => threadChainStatus(t.id));
    const title = () => threadById().get(target())?.title || t.title || "未命名会话";
    return (
      <div class={["mobile-tab-row", { active: current() }]}>
        <button type="button" data-search-nav-item="true" class="mobile-tab-main"
          aria-current={current() ? "true" : undefined} onClick={() => void open(target())}>
          <ThreadKindIcon thread={t} size={17} />
          <span>
            <strong>{title()}</strong>
            <small>
              <Show when={current()}>当前 · </Show>
              <Show when={isTabPinned(t.id)}>已固定 · </Show>
              {projectShortName(project())} · {t.terminalThread ? "终端" : "会话"}
              <Show when={status().phaseLabel !== "空闲"}> · {status().phaseLabel}</Show>
            </small>
          </span>
        </button>
        <Show when={current()}>
          <button type="button" class="mobile-tab-action" aria-label="当前标签操作" aria-haspopup="menu"
            onClick={() => { props.onClose(); setMobileTabMenu(t.id); }}><IconMoreHorizontal size={18} /></button>
        </Show>
        <Show when={manageMode() && (!hostWindowTabs() || hostWindowTabs()?.canClose === true)}>
          <button type="button" class="mobile-tab-action mobile-tab-close" aria-label={`关闭标签 ${title()}`}
            disabled={closing() || (!!hostWindowTabs() && isTabPinned(t.id))}
            onClick={() => void closeMobileTab(t.id)}><IconX size={18} /></button>
        </Show>
      </div>
    );
  };

  const renderSessionRow = (t: ThreadMeta, showProject: boolean) => {
    const pKey = () => projectKeyForThread(visible(), t);
    const pName = () => projectShortName(pKey());
    const pColor = () => projectColor(pKey());
    const st = () => threadChainStatus(t.id);
    const opened = () => isTabOpen(t.id);
    const pinned = () => isTabPinned(t.id);
    const starred = () => isChainStarred(t.id);
    const canStar = () => !t.roamingRole && !t.subagent;
    const active = () => activeTabRootId() === t.id;
    const badge = () => threadBadgeInfo(t);
    const target = () => activeTab() === "open" ? hostTabThread(t.id) ?? t.id : t.id;

    return (
      <div
        data-search-nav-item="true"
        class={["session-search-recent", "session-manager-row", { active: active(), opened: opened() }]}
        role="button"
        tabindex={0}
        onClick={() => void open(target())}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            void open(target());
          }
        }}
      >
        <span class={`thread-agent ${badge().cls} session-manager-icon`} title={badge().title}>
          <ThreadKindIcon thread={t} size={13} />
        </span>

        <span class="session-search-recent-main">
          <span class="session-manager-title-line">
            <span class="session-search-title-text">{threadById().get(target())?.title || t.title || "未命名会话"}</span>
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
            <Show when={starred()}>
              <span class="session-manager-pill starred">已收藏</span>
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

        <Show when={!isMobileViewport() || manageMode()}>
          <div class="session-manager-actions" onClick={(e) => e.stopPropagation()}>
            <Show when={st().running}>
              <button
                type="button"
                class="session-manager-act danger"
                title="停止任务"
                aria-label={`停止任务 ${threadById().get(target())?.title || t.title || "未命名会话"}`}
                onClick={() => void confirmStop(t)}
              >
                <IconStop size={12} />
              </button>
            </Show>
            <Show
              when={
                !isMobileViewport() && canAddNewColumn() &&
                openTabIds().length > 0 &&
                (!opened() || canSplitTabToNewColumn(t.id).allowed)
              }
            >
              <button
                type="button"
                class="session-manager-act"
                title="在右侧分屏打开"
                onClick={() => {
                  props.onClose();
                  void splitColumn({
                    anchorColumnId: focusedColumnId(),
                    side: "right",
                    openThreadId: t.id,
                  });
                }}
              >
                <IconSplitRight size={12} />
              </button>
            </Show>
            <Show when={canStar()}>
              <button
                type="button"
                class={["session-manager-act", { starred: starred() }]}
                title={starred() ? "取消收藏" : "收藏会话"}
                aria-label={starred() ? "取消收藏" : "收藏会话"}
                onClick={() => void toggleStar(t)}
              >
                <IconStar size={12} filled={starred()} />
              </button>
            </Show>
            <Show when={!hostWindowTabs() || (hostTabSession() && opened())}>
              <button
                type="button"
                class={["session-manager-act", { active: pinned() }]}
                title={pinned() ? "取消固定标签" : "固定到标签栏"}
                aria-label={pinned() ? "取消固定标签" : "固定到标签栏"}
                onClick={() => togglePinTab(t.id)}
              >
                <IconPin size={12} filled={pinned()} />
              </button>
            </Show>
            <Show when={opened() && (!hostWindowTabs() || (hostWindowTabs()?.canClose && !pinned()))}>
              <button
                type="button"
                class="session-manager-act"
                title="关闭标签（保留会话）"
                aria-label={`关闭标签 ${threadById().get(target())?.title || t.title || "未命名会话"}`}
                onClick={() => void closeTab(t.id, { force: true })}
              >
                <IconX size={12} />
              </button>
            </Show>
            <button
              type="button"
              class="session-manager-act danger"
              title="删除会话"
              aria-label={`删除会话 ${threadById().get(target())?.title || t.title || "未命名会话"}`}
              onClick={() => void confirmDelete(t)}
            >
              <IconTrash size={12} />
            </button>
          </div>
        </Show>
      </div>
    );
  };

  return (
    <div class="modal-backdrop" onMouseDown={(e) => e.target === e.currentTarget && props.onClose()}>
      <div ref={modalRef} class="modal session-search-modal" role="dialog" aria-modal="true" aria-label="全部会话管理器">
        <label class="session-search-input">
          <IconSearch size={15} />
          <input
            ref={inputRef}
            type="search"
            placeholder={isMobileViewport() ? "搜索会话和内容" : "搜索全部会话标题、提问和回复…"}
            value={query()}
            onInput={(e) => search(e.currentTarget.value)}
          />
          <span class="session-search-kbd-hint">↑↓ 选择 · Enter 打开 · Esc 关闭</span>
          <button type="button" class="icon-btn" title="关闭" onClick={props.onClose}>
            <IconX size={15} />
          </button>
        </label>

        <Show when={allSessionsProjectFilter()}>
          {(projPath) => (
            <div class="rail-project-filter-bar session-search-proj-bar">
              <span class="rail-project-filter-dot" style={{ background: projectColor(projPath()) }} />
              <span class="rail-project-filter-name" title={projPath()}>
                仅看项目：{projectShortName(projPath())}
              </span>
              <button
                type="button"
                class="rail-project-filter-clear"
                title="清除项目筛选"
                onClick={() => setAllSessionsProjectFilter(null)}
              >
                <IconX size={11} />
              </button>
            </div>
          )}
        </Show>

        <Show when={!query().trim()}>
          <div class="session-manager-tabs" role="tablist">
            <button
              type="button"
              role="tab"
              aria-selected={activeTab() === "all" ? "true" : "false"}
              class={["session-manager-tab", { active: activeTab() === "all" }]}
              onClick={() => { setActiveTab("all"); focusSearch(); }}
            >
              全部 ({allRoots().length})
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={activeTab() === "starred" ? "true" : "false"}
              class={["session-manager-tab", { active: activeTab() === "starred" }]}
              onClick={() => { setActiveTab("starred"); focusSearch(); }}
            >
              收藏 ({starredList().length})
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={activeTab() === "open" ? "true" : "false"}
              class={["session-manager-tab", { active: activeTab() === "open" }]}
              onClick={() => { setActiveTab("open"); focusSearch(); }}
            >
              {hostWindowTabs() ? "目标机标签" : "已打开标签"}<Show when={!hostWindowTabsNotice()}> ({openList().length})</Show>
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={activeTab() === "running" ? "true" : "false"}
              class={["session-manager-tab", { active: activeTab() === "running" }]}
              onClick={() => { setActiveTab("running"); focusSearch(); }}
            >
              运行中 ({runningList().length})
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={activeTab() === "unread" ? "true" : "false"}
              class={["session-manager-tab", { active: activeTab() === "unread" }]}
              onClick={() => { setActiveTab("unread"); focusSearch(); }}
            >
              未读 ({unreadList().length})
            </button>
            <Show when={isMobileViewport() && hostWindowTabs()} fallback={
              <button
                type="button"
                role="tab"
                aria-selected={activeTab() === "closed" ? "true" : "false"}
                class={["session-manager-tab", { active: activeTab() === "closed" }]}
                onClick={() => { setActiveTab("closed"); focusSearch(); }}
              >
                最近关闭 ({closedList().length})
              </button>
            }>
              {/* The Host publishes only open tabs, never a phone-local recently-closed list. */}
              <button type="button" class="session-manager-tab" onClick={() => {
                setActiveTab("open");
                void refreshHostWindowTabs();
              }}>刷新标签</button>
            </Show>
            <Show when={activeTab() === "all" && isMultiProject()}>
              <button
                type="button"
                class="session-manager-collapse-all"
                title={allProjectsCollapsed() ? "展开全部项目分组" : "折叠全部项目分组"}
                onClick={toggleAllProjectsCollapsed}
              >
                {allProjectsCollapsed() ? "全部展开" : "全部折叠"}
              </button>
            </Show>
          </div>
        </Show>

        <Show when={showMobileManageBar()}>
          <div class="mobile-session-manage-bar">
            <span class="mobile-session-manage-hint">
              {manageMode()
                ? (activeTab() === "open" ? "管理模式 · 点击 × 关闭标签" : "管理模式 · 可停止任务、关闭标签或删除会话")
                : (activeTab() === "open" ? "点击切换标签" : "点击切换会话")}
            </span>
            <button
              type="button"
              class={["mobile-manage-toggle", { active: manageMode() }]}
              aria-pressed={manageMode() ? "true" : "false"}
              onClick={() => setManageMode((v) => !v)}
            >
              {manageMode() ? "完成" : "管理"}
            </button>
          </div>
        </Show>

        <div
          ref={resultsRef}
          class="session-search-results"
          onMouseMove={(e) => {
            const navEl = (e.target as HTMLElement | null)?.closest<HTMLElement>("[data-search-nav-item]");
            if (navEl && navEl !== selectedNavEl && resultsRef?.contains(navEl)) {
              selectNavElement(navEl, false);
            }
          }}
        >
          <Show when={!query().trim()}>
            <Show when={activeTab() === "all"}>
              <For
                each={groupedByProject()}
                fallback={<div class="session-search-empty">暂无会话记录</div>}
              >
                {(group) => {
                  const collapsed = () => isProjectCollapsed(group.key);
                  const collapsible = () => isMultiProject() && group.threads.length > PROJECT_RECENT_LIMIT;
                  const expanded = () => expandedGroups().has(group.key);
                  const visibleThreads = () =>
                    collapsible() && !expanded()
                      ? group.threads.slice(0, PROJECT_RECENT_LIMIT)
                      : group.threads;

                  return (
                    <div class={["session-manager-group", { collapsed: collapsed() }]} data-project-group={group.key}>
                      <button
                        type="button"
                        class={["session-search-section", "session-manager-group-head", { collapsed: collapsed() }]}
                        aria-expanded={!collapsed() ? "true" : "false"}
                        title={`${group.key}（点击${collapsed() ? "展开" : "折叠"}项目）`}
                        onClick={() => toggleProjectCollapse(group.key)}
                      >
                        <span class="session-manager-proj-dot" style={{ background: group.color }} />
                        <span class="session-manager-group-name">{group.name}</span>
                        <span class="session-manager-group-path">{group.key}</span>
                        <span class="session-manager-group-count">{group.threads.length}</span>
                        <IconChevron size={12} open={!collapsed()} />
                      </button>
                      <Show when={!collapsed()}>
                        <For each={visibleThreads()}>{(t) => renderSessionRow(t, false)}</For>
                        <Show when={collapsible()}>
                          <button
                            type="button"
                            class={["session-manager-group-more", { expanded: expanded() }]}
                            onClick={() => toggleGroupExpand(group.key)}
                          >
                            <IconChevron size={12} open={expanded()} />
                            <span>
                              {expanded()
                                ? "收起"
                                : `展开其余 ${group.threads.length - PROJECT_RECENT_LIMIT} 个会话`}
                            </span>
                          </button>
                        </Show>
                      </Show>
                    </div>
                  );
                }}
              </For>
            </Show>

            <Show when={activeTab() === "starred"}>
              <For
                each={starredList()}
                fallback={<div class="session-search-empty">暂无收藏的会话</div>}
              >
                {(t) => renderSessionRow(t, true)}
              </For>
            </Show>

            <Show when={activeTab() === "open"}>
              <Show when={isMobileViewport() && hostWindowTabs() && state.currentId &&
                !hostWindowTabs()?.tabs.some(t => t.rootId === activeTabRootId())}>
                <div class="mobile-history-view">
                  <span>仅查看 · {threadById().get(state.currentId!)?.title || "未命名会话"}</span>
                  <button type="button" class="btn secondary" onClick={() => {
                    const current = hostWindowTabs()?.current;
                    if (current) void open(current);
                    else { props.onClose(); closeThread(); }
                  }}>结束查看</button>
                </div>
              </Show>
              <Show when={hostWindowTabs()?.revision && !hostTabSession()}>
                <div class="mobile-tab-note">当前目标机不支持从这里添加或移动标签，仅可查看会话</div>
              </Show>
              <For
                each={openList()}
                fallback={
                  <div class="session-search-empty" role="status">
                    <Show when={hostWindowTabsNotice()} fallback="当前没有已打开的会话标签">
                      <strong>{hostWindowTabsNotice()}</strong>
                      <p>可在「全部」中查找会话。</p>
                      <button type="button" class="btn secondary" style={{ "margin-top": "12px" }} onClick={() => void refreshHostWindowTabs()}>重新读取标签</button>
                    </Show>
                  </div>
                }
              >
                {(t) => <Show when={isMobileViewport()} fallback={renderSessionRow(t, true)}>{mobileOpenRow(t)}</Show>}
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
              each={filteredResults()}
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
                    <button
                      type="button"
                      data-search-nav-item="true"
                      class="session-search-title"
                      onClick={() => void open(r.threadId)}
                    >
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
                          data-search-nav-item="true"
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
