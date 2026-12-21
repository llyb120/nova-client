import { confirm, message } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { Portal } from "@solidjs/web";
import { hostTabSession, hostWindowTabs, hostWindowTabsNotice, savedCli } from "../starlink/windowTabs";
import { isMobileViewport, mobileTabMenu, setMobileTabMenu } from "../responsive";
import { api } from "../ipc";
import { setPanel as setBotPanel } from "../bots/runtime";
import {
  ALL_COLUMNS_SCOPE,
  activeTabRootId,
  activateTab,
  canAddNewColumn,
  canSplitTabToNewColumn,
  chainMembersOf,
  closedTabIds,
  closeOtherTabGroups,
  closeOtherTabs,
  closeTab,
  closeTabGroup,
  closeTabsToRight,
  columnOfTab,
  currentSessionBridge,
  focusedColumnId,
  hostTabThread,
  isTabGroupCollapsed,
  isTabOpen,
  isTabPinned,
  moveGroupToColumn,
  moveTabToColumn,
  openAllSessionsModal,
  openNewSessionForProject,
  openNewSessionInColumn,
  openTabGroupKeys,
  openTabGroups,
  openTabIds,
  orderedOpenTabIds,
  paneColumns,
  pinnedOpenTabIds,
  projectColor,
  projectKeyForThread,
  projectShortName,
  reopenLastClosedTab,
  reorderTabGroups,
  reorderTabs,
  splitColumn,
  stopThreadTask,
  tabIdsInGroup,
  threadChainStatus,
  togglePinTab,
  toggleTabGroupCollapsed,
  visibleThreadsList,
} from "../sessionTabsStore";
import { draggedTabState, setDraggedTabState } from "../paneLayoutStore";
import {
  createTerminalThread,
  deleteThread,
  markThreadSwitchPointerDown,
  refreshThreads,
  setState,
  showToast,
  state,
} from "../store";
import type { ThreadMeta } from "../types";
import { isScratch, threadBadgeInfo } from "../utils";
import {
  IconChevron,
  IconChevronLeft,
  IconChevronRight,
  IconCopy,
  IconDownload,
  IconFolder,
  IconGitBranch,
  IconLayers,
  IconPanelRight,
  IconPencil,
  IconPin,
  IconPlus,
  IconRefresh,
  IconSearch,
  IconShare,
  IconSplitRight,
  IconStar,
  IconStop,
  IconStopwatch,
  IconTerminal,
  IconTrash,
  IconUndo,
  IconX,
  ThreadKindIcon,
} from "./icons";
import { WindowControls } from "./TitleBar";

function stageDisplayLabel(thread: ThreadMeta, rootId: string): string {
  if (thread.id === rootId) return "主会话";
  if (thread.subagent) return thread.title.replace(/^\[(?:Agent|分身)\]\s*/, "").trim() || "子 Agent";
  const fireJudge = thread.title.match(/^\[Fire\]\s*判断\s+(\d+)/);
  if (fireJudge) return `判断 ${fireJudge[1]}`;
  const fireStage = thread.title.match(/^\[Fire\]\s*阶段\s+(\d+)/);
  if (fireStage) return `阶段 ${fireStage[1]}`;
  return thread.title.replace(/^\[(?:Stage|Fire)\]\s*/, "").trim() || "阶段";
}

function fmtShortTime(ts: number): string {
  const d = new Date(ts);
  const now = new Date();
  return d.toDateString() === now.toDateString()
    ? d.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" })
    : d.toLocaleDateString("zh-CN", { month: "2-digit", day: "2-digit" });
}

/** 顶栏右上角复用的「全部会话下拉 + 右侧栏开关」工具组（侧栏闭合时挂在最右分屏顶栏，侧栏展开时挂在右侧栏顶栏）。 */
export function GlobalTitlebarTools() {
  const [allMenuOpen, setAllMenuOpen] = createSignal(false);
  const [allMenuQuery, setAllMenuQuery] = createSignal("");
  const [allMenuCoords, setAllMenuCoords] = createSignal<{ right: number; top: number }>({ right: 12, top: 46 });
  let allMenuBtnRef: HTMLButtonElement | undefined;
  let allMenuPopRef: HTMLDivElement | undefined;

  const visibleThreads = createMemo(() => visibleThreadsList(state.threads));
  const threadById = createMemo(() => new Map(visibleThreads().map((t) => [t.id, t])));
  const canToggleWorkspace = createMemo(
    () => !!(currentSessionBridge()?.canToggleWorkspace && currentSessionBridge()?.toggleWorkspace),
  );
  const workspaceActive = createMemo(
    () => !!(currentSessionBridge()?.workspaceOpen || currentSessionBridge()?.worldlineOpen),
  );

  const closedTabs = createMemo(() => {
    if (!allMenuOpen()) return [];
    const map = threadById();
    return closedTabIds()
      .map((id) => map.get(id))
      .filter((t): t is ThreadMeta => !!t && !isTabOpen(t.id));
  });

  const groupedAllRoots = createMemo(() => {
    if (!allMenuOpen()) return [];
    const all = visibleThreads();
    const validIds = new Set(all.map((t) => t.id));
    const roots = all.filter((t) => !t.parentThreadId || !validIds.has(t.parentThreadId));
    const q = allMenuQuery().trim().toLowerCase();
    const filtered = q
      ? roots.filter((t) => {
          const pKey = projectKeyForThread(all, t);
          return (
            (t.title || "").toLowerCase().includes(q) ||
            projectShortName(pKey).toLowerCase().includes(q) ||
            pKey.toLowerCase().includes(q) ||
            (t.worktree?.branch || "").toLowerCase().includes(q)
          );
        })
      : roots;
    const groups = new Map<string, { key: string; name: string; color: string; threads: ThreadMeta[] }>();
    for (const t of filtered) {
      const key = projectKeyForThread(all, t);
      let g = groups.get(key);
      if (!g) {
        g = { key, name: projectShortName(key), color: projectColor(key), threads: [] };
        groups.set(key, g);
      }
      g.threads.push(t);
    }
    const list = [...groups.values()];
    for (const g of list) {
      g.threads.sort((a, b) => Number(isTabOpen(b.id)) - Number(isTabOpen(a.id)) || b.updatedAt - a.updatedAt);
    }
    list.sort((a, b) => (b.threads[0]?.updatedAt ?? 0) - (a.threads[0]?.updatedAt ?? 0));
    return list;
  });

  const openAllMenu = () => {
    if (allMenuOpen()) {
      setAllMenuOpen(false);
      return;
    }
    setAllMenuQuery("");
    if (allMenuBtnRef) {
      const rect = allMenuBtnRef.getBoundingClientRect();
      setAllMenuCoords({
        right: Math.max(8, window.innerWidth - rect.right),
        top: rect.bottom + 4,
      });
    }
    setAllMenuOpen(true);
  };

  onSettled(() => {
    const onDown = (e: MouseEvent) => {
      const target =
        e.target instanceof Element
          ? e.target
          : ((e.target as Node | null)?.parentElement ?? null);
      if (
        allMenuOpen() &&
        !target?.closest(".all-tabs-popover") &&
        (!allMenuBtnRef || !allMenuBtnRef.contains(target))
      ) {
        setAllMenuOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && allMenuOpen()) setAllMenuOpen(false);
    };
    window.addEventListener("mousedown", onDown, true);
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("mousedown", onDown, true);
      window.removeEventListener("keydown", onKey, true);
    };
  });

  return (
    <>
      <div class="session-tabs-tools">
        <button
          ref={allMenuBtnRef}
          type="button"
          class={["session-tabs-tool-btn", { active: allMenuOpen() }]}
          title="全部会话菜单（按项目分组）"
          aria-label="全部会话菜单"
          aria-expanded={allMenuOpen() ? "true" : "false"}
          onClick={openAllMenu}
        >
          <IconChevron size={13} open />
        </button>

        <button
          type="button"
          class={[
            "session-tabs-tool-btn",
            "session-tabs-workspace-btn",
            {
              active: canToggleWorkspace() && workspaceActive(),
              placeholder: !canToggleWorkspace(),
            },
          ]}
          disabled={!canToggleWorkspace()}
          tabindex={canToggleWorkspace() ? 0 : -1}
          aria-hidden={!canToggleWorkspace() ? "true" : undefined}
          title={
            canToggleWorkspace()
              ? workspaceActive()
                ? "收起右侧栏（文件、Git 与时间线）"
                : "打开右侧栏（文件、Git 与时间线）"
              : undefined
          }
          aria-label={
            canToggleWorkspace()
              ? workspaceActive()
                ? "收起右侧栏"
                : "打开右侧栏"
              : undefined
          }
          aria-expanded={canToggleWorkspace() ? (workspaceActive() ? "true" : "false") : undefined}
          onClick={() => {
            if (canToggleWorkspace()) currentSessionBridge()?.toggleWorkspace?.();
          }}
        >
          <IconPanelRight size={14} />
        </button>
      </div>

      <Show when={allMenuOpen()}>
        <Portal>
          <div
            ref={allMenuPopRef}
            class="all-tabs-popover"
            style={{ top: `${allMenuCoords().top}px`, right: `${allMenuCoords().right}px` }}
            role="menu"
            aria-label="全部会话列表"
          >
            <div class="all-tabs-search">
              <IconSearch size={13} />
              <input
                type="search"
                placeholder="筛选标签或项目…"
                value={allMenuQuery()}
                onInput={(e) => setAllMenuQuery(e.currentTarget.value)}
                ref={(el) => queueMicrotask(() => el.focus())}
              />
            </div>

            <div class="all-tabs-scroll">
              <Show when={!allMenuQuery().trim() && closedTabs().length > 0}>
                <div class="all-tabs-section">
                  <div class="all-tabs-section-head">
                    <span>最近关闭</span>
                    <button
                      type="button"
                      class="all-tabs-link-btn"
                      onClick={() => {
                        setAllMenuOpen(false);
                        void reopenLastClosedTab();
                      }}
                    >
                      <IconUndo size={11} />
                      恢复上一个
                    </button>
                  </div>
                  <For each={closedTabs().slice(0, 5)}>
                    {(t) => {
                      const pKey = () => projectKeyForThread(visibleThreads(), t);
                      return (
                        <button
                          type="button"
                          class="all-tabs-row closed"
                          onClick={() => {
                            setAllMenuOpen(false);
                            void activateTab(t.id, { userSelection: true });
                          }}
                        >
                          <ThreadKindIcon thread={t} size={13} />
                          <span class="all-tabs-row-title">{t.title || "未命名会话"}</span>
                          <span class="all-tabs-row-proj" style={{ "--tab-project-color": projectColor(pKey()) }}>
                            {projectShortName(pKey())}
                          </span>
                        </button>
                      );
                    }}
                  </For>
                </div>
              </Show>

              <For
                each={groupedAllRoots()}
                fallback={<div class="all-tabs-empty">没有匹配的会话</div>}
              >
                {(group) => (
                  <div class="all-tabs-group">
                    <div class="all-tabs-group-head" title={group.key}>
                      <span class="all-tabs-group-dot" style={{ background: group.color }} />
                      <span class="all-tabs-group-name">{group.name}</span>
                      <span class="all-tabs-group-count">{group.threads.length}</span>
                    </div>
                    <For each={group.threads.slice(0, allMenuQuery().trim() ? 20 : 8)}>
                      {(t) => {
                        const st = () => threadChainStatus(t.id);
                        const opened = () => isTabOpen(t.id);
                        const pinned = () => isTabPinned(t.id);
                        const active = () => activeTabRootId() === t.id;
                        return (
                          <div
                            class={["all-tabs-row", { active: active(), opened: opened() }]}
                            onClick={() => {
                              setAllMenuOpen(false);
                              void activateTab(t.id, { userSelection: true });
                            }}
                          >
                            <ThreadKindIcon thread={t} size={13} />
                            <span class="all-tabs-row-title">{t.title || "未命名会话"}</span>
                            <Show when={t.worktree?.branch}>
                              <span class="all-tabs-row-branch">⎇ {t.worktree!.branch}</span>
                            </Show>
                            <Show when={st().waiting}>
                              <span class="all-tabs-pill waiting">等待</span>
                            </Show>
                            <Show when={!st().waiting && st().running}>
                              <span class="all-tabs-pill running">运行</span>
                            </Show>
                            <Show when={st().unread > 0}>
                              <span class="all-tabs-pill unread">{st().unread}</span>
                            </Show>
                            <Show when={pinned()}>
                              <span class="all-tabs-pin-tag" title="已固定"><IconPin size={10} filled /></span>
                            </Show>
                            <Show when={!opened()}>
                              <span class="all-tabs-row-time">{fmtShortTime(t.updatedAt)}</span>
                            </Show>
                            <Show
                              when={
                                canAddNewColumn() &&
                                openTabIds().length > 0 &&
                                (!opened() || canSplitTabToNewColumn(t.id).allowed)
                              }
                            >
                              <button
                                type="button"
                                class="all-tabs-row-split"
                                title="在右侧分屏打开"
                                aria-label={`在右侧分屏打开 ${t.title || "未命名会话"}`}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  setAllMenuOpen(false);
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
                            <Show when={opened() && !pinned() && (!hostWindowTabs() || hostWindowTabs()?.canClose)}>
                              <button
                                type="button"
                                class="all-tabs-row-close"
                                title="关闭标签"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void closeTab(t.id);
                                }}
                              >
                                <IconX size={11} />
                              </button>
                            </Show>
                          </div>
                        );
                      }}
                    </For>
                  </div>
                )}
              </For>
            </div>

            <div class="all-tabs-footer">
              <button
                type="button"
                class="all-tabs-footer-btn"
                onClick={() => {
                  setAllMenuOpen(false);
                  openAllSessionsModal("all");
                }}
              >
                <IconSearch size={12} />
                打开全部会话管理器
                <kbd>Ctrl+K</kbd>
              </button>
            </div>
          </div>
        </Portal>
      </Show>
    </>
  );
}

export interface SessionTabsProps {
  columnId: string;
  columnIndex: number;
  columnCount: number;
  focused: boolean;
  /** 全屏模式（新会话页 / 日程 / 知识图谱）：合并展示所有分屏列的已打开标签，且无激活态高亮。 */
  allColumns?: boolean;
  showGlobalTools?: boolean;
  showWindowControls?: boolean;
  onOpenStarlinkSettings?: () => void;
}

/** 分屏列独立 Chrome 风格顶部会话标签栏：每列拥有独立标签与项目组，支持跨列拖拽、右键 N+1 横向切屏与一键分屏/合并。 */
export function SessionTabs(props: SessionTabsProps) {
  let stripRef: HTMLDivElement | undefined;
  let middleDownTabId: string | null = null;
  let middleClosedTabId: string | null = null;
  const [canScrollLeft, setCanScrollLeft] = createSignal(false);
  const [canScrollRight, setCanScrollRight] = createSignal(false);
  const [dropTabTarget, setDropTabTarget] = createSignal<{ id: string; after: boolean } | null>(null);
  const [dropGroupTarget, setDropGroupTarget] = createSignal<{ key: string; after: boolean } | null>(null);
  const [stripDropActive, setStripDropActive] = createSignal(false);
  const [renamingId, setRenamingId] = createSignal<string | null>(null);
  const [renameDraft, setRenameDraft] = createSignal("");

  type TabMenu = { x: number; y: number; rootId: string };
  const [desktopMenu, setDesktopMenu] = createSignal<TabMenu | null>(null);
  // 手机通过已打开列表调用焦点列的原菜单，继续复用阶段、分支、分享和导出操作。
  const ctxMenu = createMemo(() => {
    const id = mobileTabMenu();
    return id && props.focused && !props.allColumns && activeTabRootId() === id
      ? { rootId: id, x: 0, y: 0 }
      : desktopMenu();
  });
  const setCtxMenu = (menu: TabMenu | null) => {
    if (!menu && mobileTabMenu()) setMobileTabMenu(null);
    setDesktopMenu(menu);
  };
  const [groupCtxMenu, setGroupCtxMenu] = createSignal<{ x: number; y: number; groupKey: string } | null>(null);

  const colId = () => props.columnId;
  const scopeId = () => (props.allColumns ? ALL_COLUMNS_SCOPE : props.columnId);
  const ownerColOf = (tabId: string) =>
    props.allColumns ? (columnOfTab(tabId)?.id ?? focusedColumnId()) : props.columnId;
  const visibleThreads = createMemo(() => visibleThreadsList(state.threads));
  const threadById = createMemo(() => new Map(visibleThreads().map((t) => [t.id, t])));
  const colActiveTabId = () => (props.allColumns ? null : activeTabRootId(colId()));

  const closedTabs = createMemo(() => {
    if (!ctxMenu()) return [];
    const map = threadById();
    return closedTabIds()
      .map((id) => map.get(id))
      .filter((t): t is ThreadMeta => !!t && !isTabOpen(t.id));
  });

  let scrollSyncFrame: number | undefined;
  const syncScrollButtons = () => {
    const el = stripRef;
    if (!el) return;
    const left = el.scrollLeft > 2;
    const right = el.scrollLeft + el.clientWidth < el.scrollWidth - 2;
    if (left !== canScrollLeft()) setCanScrollLeft(left);
    if (right !== canScrollRight()) setCanScrollRight(right);
  };
  const scheduleScrollSync = (ensureActiveId?: string | null) => {
    if (scrollSyncFrame !== undefined) cancelAnimationFrame(scrollSyncFrame);
    scrollSyncFrame = requestAnimationFrame(() => {
      scrollSyncFrame = undefined;
      const el = stripRef;
      if (!el) return;
      if (ensureActiveId) {
        const activeEl = el.querySelector<HTMLElement>(`.session-tab[data-tab-id="${CSS.escape(ensureActiveId)}"]`);
        if (activeEl) {
          const stripRect = el.getBoundingClientRect();
          const tabRect = activeEl.getBoundingClientRect();
          if (tabRect.left < stripRect.left + 8 || tabRect.right > stripRect.right - 8) {
            activeEl.scrollIntoView({ block: "nearest", inline: "nearest" });
          }
        }
      }
      syncScrollButtons();
    });
  };

  onSettled(() => {
    const el = stripRef;
    const clearMiddlePress = () => {
      middleDownTabId = null;
    };
    window.addEventListener("mouseup", clearMiddlePress);
    window.addEventListener("blur", clearMiddlePress);
    if (!el) {
      return () => {
        window.removeEventListener("mouseup", clearMiddlePress);
        window.removeEventListener("blur", clearMiddlePress);
      };
    }
    syncScrollButtons();
    const ro = new ResizeObserver(() => scheduleScrollSync(null));
    ro.observe(el);
    return () => {
      window.removeEventListener("mouseup", clearMiddlePress);
      window.removeEventListener("blur", clearMiddlePress);
      if (scrollSyncFrame !== undefined) cancelAnimationFrame(scrollSyncFrame);
      ro.disconnect();
    };
  });

  createEffect(
    () => [
      orderedOpenTabIds(scopeId()).length,
      openTabGroupKeys(scopeId()).map((k) => `${k}:${isTabGroupCollapsed(k) ? 1 : 0}`).join("|"),
      colActiveTabId(),
    ] as const,
    ([, , activeId]) => {
      scheduleScrollSync(activeId);
    },
  );

  const closePopovers = () => {
    setCtxMenu(null);
    setGroupCtxMenu(null);
  };

  onSettled(() => {
    const onDown = (e: MouseEvent) => {
      const target =
        e.target instanceof Element
          ? e.target
          : ((e.target as Node | null)?.parentElement ?? null);
      if (ctxMenu() && !target?.closest(".tab-ctx-menu")) {
        setCtxMenu(null);
      }
      if (groupCtxMenu() && !target?.closest(".group-ctx-menu")) {
        setGroupCtxMenu(null);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") closePopovers();
    };
    window.addEventListener("mousedown", onDown, true);
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("mousedown", onDown, true);
      window.removeEventListener("keydown", onKey, true);
    };
  });

  const scrollStrip = (delta: number) => {
    if (!stripRef) return;
    stripRef.scrollBy({ left: delta, behavior: "smooth" });
  };

  const startRename = (thread: ThreadMeta) => {
    setCtxMenu(null);
    if (isMobileViewport()) {
      const title = window.prompt("重命名会话", thread.title);
      if (title) void commitRename(thread, title);
      return;
    }
    setRenameDraft(thread.title || "");
    setRenamingId(thread.id);
  };

  const commitRename = async (thread: ThreadMeta, title = renameDraft()) => {
    const next = title.trim();
    setRenamingId(null);
    if (!next || next === thread.title) return;
    try {
      await api.renameThread(thread.id, next);
      setState((s) => {
        if (s.currentId === thread.id) s.title = next;
        const item = s.threads.find((t) => t.id === thread.id);
        if (item) item.title = next;
      });
    } catch (err) {
      void message(String(err), { kind: "error" });
    }
  };

  const toggleStar = async (thread: ThreadMeta) => {
    const starred = !thread.starred;
    setState((s) => {
      const item = s.threads.find((t) => t.id === thread.id);
      if (item) item.starred = starred;
    });
    try {
      await api.setThreadStarred(thread.id, starred);
      void refreshThreads();
    } catch (err) {
      setState((s) => {
        const item = s.threads.find((t) => t.id === thread.id);
        if (item) item.starred = !starred;
      });
      void message(String(err), { kind: "error" });
    }
  };

  const confirmDeleteSession = async (thread: ThreadMeta) => {
    setCtxMenu(null);
    const members = chainMembersOf(visibleThreads(), thread.id);
    const childCount = Math.max(0, members.length - 1);
    const ok = await confirm(
      thread.terminalThread
        ? `删除终端会话「${thread.title || "未命名会话"}」？其中的终端进程将被结束。${childCount > 0 ? `\n\n该任务下的 ${childCount} 个阶段会话也会一起删除。` : ""}`
        : `删除会话「${thread.title || "未命名会话"}」？聊天记录将一并删除。${childCount > 0 ? `\n\n该任务下的 ${childCount} 个阶段会话也会一起删除。` : ""}`,
      {
        title: thread.terminalThread ? "删除终端会话" : "删除会话",
        kind: "warning",
      },
    );
    if (!ok) return;
    await deleteThread(thread.id);
  };

  const openContextMenu = (e: MouseEvent, rootId: string) => {
    e.preventDefault();
    e.stopPropagation();
    setGroupCtxMenu(null);
    const menuWidth = 272;
    const menuMaxH = 500;
    const x = Math.max(8, Math.min(e.clientX, window.innerWidth - menuWidth - 8));
    const y = Math.max(8, Math.min(e.clientY, window.innerHeight - Math.min(menuMaxH, window.innerHeight - 16) - 8));
    setCtxMenu({ x, y, rootId });
  };

  const openGroupContextMenu = (e: MouseEvent, groupKey: string) => {
    e.preventDefault();
    if (hostWindowTabs()) return;
    e.stopPropagation();
    setCtxMenu(null);
    const menuWidth = 248;
    const menuMaxH = 360;
    const x = Math.max(8, Math.min(e.clientX, window.innerWidth - menuWidth - 8));
    const y = Math.max(8, Math.min(e.clientY, window.innerHeight - Math.min(menuMaxH, window.innerHeight - 16) - 8));
    setGroupCtxMenu({ x, y, groupKey });
  };

  // 单标签右键菜单数据
  const ctxMeta = createMemo(() => {
    const m = ctxMenu();
    if (!m) return null;
    const root = threadById().get(m.rootId);
    if (!root) return null;
    const status = threadChainStatus(root.id);
    const bridge = currentSessionBridge();
    const isActiveChain = activeTabRootId() === root.id && props.focused;
    const activeBridge = isActiveChain && bridge ? bridge : null;
    const pKey = projectKeyForThread(visibleThreads(), root);
    const ownerColumnId = columnOfTab(root.id)?.id ?? colId();
    const ordered = orderedOpenTabIds(ownerColumnId);
    const tabIndex = ordered.indexOf(root.id);
    const hasRightUnpinned = tabIndex >= 0 && ordered.slice(tabIndex + 1).some((id) => !isTabPinned(id));
    const hasOtherUnpinned = ordered.some((id) => id !== root.id && !isTabPinned(id));
    const pinned = isTabPinned(root.id);
    const splitNew = canSplitTabToNewColumn(root.id);
    return {
      x: m.x,
      y: m.y,
      root,
      status,
      activeBridge,
      pKey,
      projectName: projectShortName(pKey),
      projectColor: projectColor(pKey),
      badge: threadBadgeInfo(root),
      pinned,
      previous: tabIndex > 0 ? ordered[tabIndex - 1] : undefined,
      next: tabIndex >= 0 ? ordered[tabIndex + 1] : undefined,
      hasRightUnpinned,
      hasOtherUnpinned,
      hasClosed: closedTabs().length > 0,
      dir: root.worktree?.path || root.cwd,
      ownerColumnId,
      splitNew,
    };
  });

  // 项目分组右键菜单数据
  const groupCtxMeta = createMemo(() => {
    const m = groupCtxMenu();
    if (!m) return null;
    const groups = openTabGroups(scopeId());
    const group = groups.find((g) => g.key === m.groupKey);
    if (!group) return null;
    const ownerColumnId = props.allColumns
      ? (columnOfTab(group.tabs[0]?.id ?? "")?.id ?? focusedColumnId())
      : colId();
    const isRealDir = !!group.key && group.key !== "__scratch__" && !isScratch(group.key);
    const hasOtherGroups = openTabGroups(ownerColumnId).some((g) => g.key !== group.key);
    const colTabs = orderedOpenTabIds(ownerColumnId);
    const groupTabCountInCol = tabIdsInGroup(group.key, ownerColumnId).length;
    const canMoveGroupToNew = canAddNewColumn() && colTabs.length > groupTabCountInCol;
    return { x: m.x, y: m.y, group, ownerColumnId, isRealDir, hasOtherGroups, canMoveGroupToNew };
  });

  onCleanup(() => {
    closePopovers();
  });

  // 渲染单个标签（以稳定字符串 tabId 驱动，切换/折叠/刷新时复用 DOM 节点不销毁重建）
  const renderTab = (tabId: string, inGroup: boolean, groupKey?: string) => {
    const thread = createMemo(() => threadById().get(tabId));
    const pKey = createMemo(() => {
      if (groupKey) return groupKey;
      const t = thread();
      return t ? projectKeyForThread(visibleThreads(), t) : "__scratch__";
    });
    const pColor = createMemo(() => projectColor(pKey()));
    const status = createMemo(() => threadChainStatus(tabId));
    const pinned = createMemo(() => isTabPinned(tabId));
    // Delay only managed remote CLIs to the committed click (not drag/mousedown).
    const selectableCli = () => !!hostTabSession() && !!savedCli(threadById().get(hostTabThread(tabId) ?? tabId));
    const active = createMemo(() => colActiveTabId() === tabId);
    const subCount = createMemo(() => {
      const s = status();
      return s.stageCount + s.subagentCount;
    });
    const isDragging = createMemo(() => {
      const drag = draggedTabState();
      return !!drag && drag.kind === "tab" && drag.tabId === tabId;
    });
    const isDropBefore = createMemo(() => {
      const target = dropTabTarget();
      return !!target && target.id === tabId && !target.after;
    });
    const isDropAfter = createMemo(() => {
      const target = dropTabTarget();
      return !!target && target.id === tabId && target.after;
    });
    const isRenaming = createMemo(() => renamingId() === tabId);
    const [hoverTitle, setHoverTitle] = createSignal<string | undefined>(undefined);

    const buildTooltip = () => {
      const t = thread();
      if (!t) return "";
      const key = pKey();
      const s = status();
      const badge = threadBadgeInfo(t);
      const lines = [t.title || "未命名会话"];
      lines.push(`项目：${projectShortName(key)} (${key})`);
      if (t.worktree?.branch) lines.push(`分支：${t.worktree.branch}`);
      if (t.model && !t.terminalThread) lines.push(`模型：${t.model}`);
      else lines.push(`类型：${badge.title}`);
      if (s.phaseLabel !== "空闲") lines.push(`状态：${s.phaseLabel}`);
      if (subCount() > 0) {
        lines.push(
          `关联：${s.stageCount > 0 ? `${s.stageCount} 个阶段` : ""}${s.stageCount > 0 && s.subagentCount > 0 ? " · " : ""}${s.subagentCount > 0 ? `${s.subagentCount} 个分身` : ""}`,
        );
      }
      return lines.join("\n");
    };

    return (
      <Show when={thread()}>
        {(t) => (
          <div
            data-tab-id={tabId}
            class={[
              "session-tab",
              {
                active: active(),
                pinned: pinned(),
                "in-group": inGroup,
                running: status().running,
                waiting: status().waiting,
                error: status().error,
                unread: status().unread > 0,
                dragging: isDragging(),
                "drop-before": isDropBefore(),
                "drop-after": isDropAfter(),
              },
            ]}
            style={{ "--tab-project-color": pColor() }}
            role="tab"
            aria-selected={active() ? "true" : "false"}
            tabindex={active() ? 0 : -1}
            draggable={(!hostWindowTabs() || hostTabSession()) && !isRenaming() ? "true" : "false"}
            title={hoverTitle() ?? (t().title || "未命名会话")}
            onMouseEnter={() => setHoverTitle(buildTooltip())}
            onMouseDown={(e) => {
              if (e.button === 1) {
                // 阻止 Chromium/WebView2 在可横向滚动的 .session-tab-strip 内触发中键自动滚屏而吞掉 auxclick。
                e.preventDefault();
                e.stopPropagation();
                middleDownTabId = tabId;
                middleClosedTabId = null;
                return;
              }
              if (e.button !== 0 || isRenaming()) return;
              if ((e.target as HTMLElement).closest("button, input")) return;
              markThreadSwitchPointerDown();
              if (!selectableCli() && (!active() || !props.focused || props.allColumns)) {
                void activateTab(tabId, { columnId: ownerColOf(tabId) });
              }
            }}
            onMouseUp={(e) => {
              if (e.button === 1 && middleDownTabId === tabId) {
                middleDownTabId = null;
                middleClosedTabId = tabId;
                e.preventDefault();
                e.stopPropagation();
                void closeTab(tabId, { columnId: ownerColOf(tabId) });
              }
            }}
            onClick={(e) => {
              if (isRenaming()) return;
              if ((e.target as HTMLElement).closest("button, input")) return;
              if (selectableCli() || !active() || !props.focused || props.allColumns) {
                void activateTab(tabId, { columnId: ownerColOf(tabId), userSelection: true });
              }
            }}
            onAuxClick={(e) => {
              if (e.button === 1) {
                e.preventDefault();
                e.stopPropagation();
                if (middleClosedTabId === tabId) {
                  middleClosedTabId = null;
                  return;
                }
                void closeTab(tabId, { columnId: ownerColOf(tabId) });
              }
            }}
            onDblClick={(e) => {
              if ((e.target as HTMLElement).closest("button, input")) return;
              e.stopPropagation();
              if (!pinned()) startRename(t());
            }}
            onContextMenu={(e) => openContextMenu(e, tabId)}
            onKeyDown={(e) => {
              if (isRenaming()) return;
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                void activateTab(tabId, { columnId: ownerColOf(tabId), userSelection: true });
              } else if (e.key === "Delete") {
                e.preventDefault();
                void closeTab(tabId, { columnId: ownerColOf(tabId) });
              } else if (e.key === "F2") {
                e.preventDefault();
                startRename(t());
              }
            }}
            onDragStart={(e) => {
              e.stopPropagation();
              setDraggedTabState({ kind: "tab", tabId, sourceColumnId: ownerColOf(tabId) });
              e.dataTransfer?.setData("text/plain", `tab:${tabId}`);
              if (e.dataTransfer) e.dataTransfer.effectAllowed = "move";
            }}
            onDragOver={(e) => {
              const drag = draggedTabState();
              if (!drag || drag.kind !== "tab" || drag.tabId === tabId) return;
              const targetColId = ownerColOf(tabId);
              const sameCol = drag.sourceColumnId === targetColId;
              if (sameCol && isTabPinned(drag.tabId) !== pinned()) return;
              e.preventDefault();
              e.stopPropagation();
              setStripDropActive(false);
              const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
              const after = e.clientX > rect.left + rect.width / 2;
              const prev = dropTabTarget();
              if (!prev || prev.id !== tabId || prev.after !== after) {
                setDropTabTarget({ id: tabId, after });
              }
            }}
            onDragLeave={() => {
              if (dropTabTarget()?.id === tabId) setDropTabTarget(null);
            }}
            onDrop={(e) => {
              const drag = draggedTabState();
              const target = dropTabTarget();
              if (!drag || drag.kind !== "tab" || !target) return;
              e.preventDefault();
              e.stopPropagation();
              setDraggedTabState(null);
              setDropTabTarget(null);
              setStripDropActive(false);
              if (drag.tabId !== target.id) {
                reorderTabs(drag.tabId, target.id, target.after, ownerColOf(target.id));
              }
            }}
            onDragEnd={() => {
              setDraggedTabState(null);
              setDropTabTarget(null);
              setStripDropActive(false);
            }}
          >
            <span class="session-tab-accent" aria-hidden="true" />

            <span class="session-tab-body">
              <Show
                when={pinned()}
                fallback={
                  <Show
                    when={status().waiting || status().error || status().running}
                    fallback={
                      <Show when={t().starred}>
                        <span class="session-tab-star-mark" title="已收藏会话" aria-hidden="true">
                          <IconStar size={10} filled />
                        </span>
                      </Show>
                    }
                  >
                    <span
                      class={[
                        "session-tab-status-dot",
                        "inline",
                        {
                          waiting: status().waiting,
                          error: !status().waiting && status().error,
                          running: !status().waiting && !status().error && status().running,
                        },
                      ]}
                      title={status().phaseLabel}
                    />
                  </Show>
                }
              >
                <span class="session-tab-icon-wrap">
                  <ThreadKindIcon thread={t()} size={13} class="session-tab-kind-icon" />
                  <Show when={status().waiting || status().error || status().running}>
                    <span
                      class={[
                        "session-tab-status-dot",
                        {
                          waiting: status().waiting,
                          error: !status().waiting && status().error,
                          running: !status().waiting && !status().error && status().running,
                        },
                      ]}
                      title={status().phaseLabel}
                    />
                  </Show>
                </span>
              </Show>

              <Show when={!pinned()}>
                <Show
                  when={!isRenaming()}
                  fallback={
                    <input
                      class="session-tab-rename-input"
                      value={renameDraft()}
                      onClick={(e) => e.stopPropagation()}
                      onInput={(e) => setRenameDraft(e.currentTarget.value)}
                      onBlur={() => void commitRename(t())}
                      onKeyDown={(e) => {
                        e.stopPropagation();
                        if (e.key === "Enter") void commitRename(t());
                        if (e.key === "Escape") setRenamingId(null);
                      }}
                      ref={(el) => queueMicrotask(() => { el.focus(); el.select(); })}
                    />
                  }
                >
                  <span class="session-tab-title">{t().title || "未命名会话"}</span>
                </Show>

                <Show when={t().worktree?.branch}>
                  <span class="session-tab-branch" title={`worktree 分支：${t().worktree!.branch}`}>
                    ⎇ {t().worktree!.branch}
                  </span>
                </Show>

                <Show when={subCount() > 0}>
                  <button
                    type="button"
                    class="session-tab-sub-badge"
                    title="点击查看关联的 Stage 与子 Agent"
                    onClick={(e) => {
                      e.stopPropagation();
                      openContextMenu(e, tabId);
                    }}
                  >
                    +{subCount()}
                  </button>
                </Show>
              </Show>
            </span>

            <Show when={status().unread > 0}>
              <span class="session-tab-unread" title={`${status().unread} 条未读结果`}>
                {status().unread > 9 ? "9+" : status().unread}
              </span>
            </Show>

            <Show when={!hostWindowTabs() || hostTabSession()}>
              <Show
                when={pinned()}
                fallback={
                  <button
                    type="button"
                    class="session-tab-close"
                    title="关闭标签（后台任务继续运行）"
                    aria-label={`关闭标签 ${t().title || "未命名会话"}`}
                    onClick={(e) => {
                      e.stopPropagation();
                      void closeTab(tabId, { columnId: ownerColOf(tabId) });
                    }}
                  >
                    <IconX size={11} />
                  </button>
                }
              >
                <button
                  type="button"
                  class="session-tab-pin-btn"
                  title="取消固定标签"
                  aria-label="取消固定标签"
                  onClick={(e) => {
                    e.stopPropagation();
                    togglePinTab(tabId);
                  }}
                >
                  <IconPin size={10} filled />
                </button>
              </Show>
            </Show>
          </div>
        )}
      </Show>
    );
  };

  // 渲染 Chrome 风格项目分组
  const renderTabGroup = (groupKey: string) => {
    const groupName = projectShortName(groupKey);
    const groupColor = projectColor(groupKey);
    const collapsed = createMemo(() => isTabGroupCollapsed(groupKey));
    const groupTabIds = createMemo<string[]>((prev) => {
      const next = tabIdsInGroup(groupKey, scopeId());
      if (prev && prev.length === next.length && prev.every((id, idx) => id === next[idx])) {
        return prev;
      }
      return next;
    });
    const hasActive = createMemo(() => {
      const activeId = colActiveTabId();
      return !!activeId && groupTabIds().includes(activeId);
    });
    const collapsedStats = createMemo(() => {
      if (!collapsed()) return { running: 0, waiting: 0, error: 0, unread: 0 };
      let running = 0;
      let waiting = 0;
      let error = 0;
      let unread = 0;
      for (const id of groupTabIds()) {
        const st = threadChainStatus(id);
        if (st.running) running += 1;
        if (st.waiting) waiting += 1;
        if (st.error) error += 1;
        unread += st.unread;
      }
      return { running, waiting, error, unread };
    });
    const isDraggingGroup = createMemo(() => {
      const drag = draggedTabState();
      return !!drag && drag.kind === "group" && drag.groupKey === groupKey && drag.sourceColumnId === colId();
    });
    const isDropBefore = createMemo(() => {
      const target = dropGroupTarget();
      return !!target && target.key === groupKey && !target.after;
    });
    const isDropAfter = createMemo(() => {
      const target = dropGroupTarget();
      return !!target && target.key === groupKey && target.after;
    });

    return (
      <div
        data-group-key={groupKey}
        class={[
          "chrome-tab-group",
          {
            collapsed: collapsed(),
            "has-active": hasActive(),
            dragging: isDraggingGroup(),
            "drop-before": isDropBefore(),
            "drop-after": isDropAfter(),
          },
        ]}
        style={{
          "--group-color": groupColor,
          "--group-tabs": String(Math.max(1, groupTabIds().length)),
        }}
        onDragOver={(e) => {
          const drag = draggedTabState();
          if (!drag || drag.kind !== "group") return;
          if (drag.sourceColumnId === colId() && drag.groupKey === groupKey) return;
          e.preventDefault();
          const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
          const after = e.clientX > rect.left + rect.width / 2;
          const prev = dropGroupTarget();
          if (!prev || prev.key !== groupKey || prev.after !== after) {
            setDropGroupTarget({ key: groupKey, after });
          }
        }}
        onDragLeave={(e) => {
          if (
            dropGroupTarget()?.key === groupKey &&
            !(e.currentTarget as HTMLElement).contains(e.relatedTarget as Node | null)
          ) {
            setDropGroupTarget(null);
          }
        }}
        onDrop={(e) => {
          const drag = draggedTabState();
          const target = dropGroupTarget();
          if (!drag || drag.kind !== "group" || !target) return;
          e.preventDefault();
          e.stopPropagation();
          setDraggedTabState(null);
          setDropGroupTarget(null);
          if (drag.sourceColumnId !== colId()) {
            void moveGroupToColumn(drag.groupKey, drag.sourceColumnId, colId());
          } else if (drag.groupKey !== target.key) {
            reorderTabGroups(drag.groupKey, target.key, target.after, colId());
          }
        }}
      >
        <button
          type="button"
          class="chrome-tab-group-pill"
          draggable={hostWindowTabs() ? "false" : "true"}
          aria-expanded={!collapsed() ? "true" : "false"}
          title={`${groupName} (${groupTabIds().length})\n${groupKey}\n${collapsed() ? "点击展开分组" : "点击折叠分组"} · 拖动可调整顺序或跨屏移动 · 右键更多操作`}
          onClick={() => toggleTabGroupCollapsed(groupKey)}
          onContextMenu={(e) => openGroupContextMenu(e, groupKey)}
          onDragStart={(e) => {
            e.stopPropagation();
            setDraggedTabState({ kind: "group", groupKey, sourceColumnId: colId() });
            e.dataTransfer?.setData("text/plain", `group:${groupKey}`);
            if (e.dataTransfer) e.dataTransfer.effectAllowed = "move";
          }}
          onDragEnd={() => {
            setDraggedTabState(null);
            setDropGroupTarget(null);
            setStripDropActive(false);
          }}
        >
          <span class="chrome-tab-group-dot" aria-hidden="true" />
          <span class="chrome-tab-group-name">{groupName}</span>
          <Show when={collapsed()}>
            <span class="chrome-tab-group-count">{groupTabIds().length}</span>
          </Show>
          <Show when={collapsed() && (collapsedStats().waiting > 0 || collapsedStats().error > 0 || collapsedStats().running > 0)}>
            <span
              class={[
                "chrome-tab-group-status-dot",
                {
                  waiting: collapsedStats().waiting > 0,
                  error: collapsedStats().waiting === 0 && collapsedStats().error > 0,
                  running: collapsedStats().waiting === 0 && collapsedStats().error === 0 && collapsedStats().running > 0,
                },
              ]}
            />
          </Show>
          <Show when={collapsed() && collapsedStats().unread > 0}>
            <span class="chrome-tab-group-unread">
              {collapsedStats().unread > 9 ? "9+" : collapsedStats().unread}
            </span>
          </Show>
        </button>

        <Show when={!collapsed()}>
          <div class="chrome-tab-group-tabs">
            <For each={groupTabIds()}>{(tabId) => renderTab(tabId, true, groupKey)}</For>
          </div>
        </Show>
      </div>
    );
  };

  const handleEmptyBarDragOver = (e: DragEvent) => {
    const drag = draggedTabState();
    if (!drag || drag.sourceColumnId === colId()) return;
    e.preventDefault();
    setStripDropActive(true);
  };

  const handleEmptyBarDrop = (e: DragEvent) => {
    const drag = draggedTabState();
    if (!drag || drag.sourceColumnId === colId()) return;
    e.preventDefault();
    e.stopPropagation();
    setDraggedTabState(null);
    setDropTabTarget(null);
    setDropGroupTarget(null);
    setStripDropActive(false);
    if (drag.kind === "tab") {
      void moveTabToColumn(drag.tabId, colId());
    } else if (drag.kind === "group") {
      void moveGroupToColumn(drag.groupKey, drag.sourceColumnId, colId());
    }
  };

  return (
    <div
      class={[
        "session-tabs-shell",
        {
          "is-focused-col": props.focused,
          "is-multi-col": props.columnCount > 1,
          "is-tab-drop-host": stripDropActive(),
        },
      ]}
      aria-label={`第 ${props.columnIndex + 1} 屏标签页`}
      onDragOver={handleEmptyBarDragOver}
      onDragLeave={(e) => {
        if (!(e.currentTarget as HTMLElement).contains(e.relatedTarget as Node | null)) {
          setStripDropActive(false);
        }
      }}
      onDrop={handleEmptyBarDrop}
    >
      <Show when={!isMobileViewport() && hostWindowTabsNotice()}>
        <button type="button" class="btn secondary small" title="查看目标机标签或重新读取"
          onClick={() => openAllSessionsModal("open")}>{hostWindowTabsNotice()}</button>
      </Show>
      <Show when={canScrollLeft()}>
        <button
          type="button"
          class="session-tabs-scroll-btn"
          title="向左滚动标签"
          aria-label="向左滚动标签"
          onClick={() => scrollStrip(-220)}
        >
          <IconChevronLeft size={13} />
        </button>
      </Show>

      <div
        ref={stripRef}
        class="session-tab-strip"
        role="tablist"
        aria-label="已打开的会话标签"
        onScroll={syncScrollButtons}
        onWheel={(e) => {
          if (!stripRef || stripRef.scrollWidth <= stripRef.clientWidth) return;
          if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) {
            e.preventDefault();
            stripRef.scrollLeft += e.deltaY;
          }
        }}
      >
        {/* 1. 左侧固定标签区 */}
        <Show when={pinnedOpenTabIds(scopeId()).length > 0}>
          <div class="chrome-pinned-zone">
            <For each={pinnedOpenTabIds(scopeId())}>{(tabId) => renderTab(tabId, false)}</For>
          </div>
        </Show>

        {/* 2. 按项目自动归组的 Chrome 标签组 */}
        <For each={openTabGroupKeys(scopeId())}>{(groupKey) => renderTabGroup(groupKey)}</For>
      </div>

      <Show when={canScrollRight()}>
        <button
          type="button"
          class="session-tabs-scroll-btn"
          title="向右滚动标签"
          aria-label="向右滚动标签"
          onClick={() => scrollStrip(220)}
        >
          <IconChevronRight size={13} />
        </button>
      </Show>

      <button
        type="button"
        class="session-tabs-new"
        title="新建会话 (Ctrl+T)"
        aria-label="新建会话"
        onPointerDown={(e) => e.stopPropagation()}
        onClick={() => {
          setBotPanel(false);
          openNewSessionInColumn(colId());
        }}
      >
        <IconPlus size={14} />
      </button>

      {/* 留白拖动区：支持拖动与双击最大化窗口，也接受跨列拖拽落点 */}
      <div class="session-tabs-drag-fill" aria-hidden="true" />

      {/* 全局快捷动作（仅最右分屏且全局右侧栏未展开时显示） */}
      <Show when={props.showGlobalTools}>
        <GlobalTitlebarTools />
      </Show>

      {/* 窗口级最小化/最大化/关闭按钮（仅最右分屏且全局右侧栏未展开时显示） */}
      <Show when={props.showWindowControls}>
        <WindowControls onOpenStarlinkSettings={props.onOpenStarlinkSettings} />
      </Show>

      {/* Chrome 风格项目分组右键菜单 */}
      <Show when={groupCtxMeta()}>
        {(gm) => (
          <Portal>
            <div
              class="ctx-menu group-ctx-menu"
              style={{ left: `${gm().x}px`, top: `${gm().y}px` }}
              role="menu"
              onMouseDown={(e) => e.stopPropagation()}
            >
              <div class="tab-ctx-summary">
                <div class="tab-ctx-summary-top">
                  <span class="tab-ctx-dot" style={{ background: gm().group.color }} />
                  <span class="tab-ctx-summary-title">{gm().group.name}</span>
                  <span class="tab-ctx-summary-badge">{gm().group.tabs.length} 个标签</span>
                </div>
                <div class="tab-ctx-summary-meta" title={gm().group.key}>
                  <span class="tab-ctx-path">{gm().group.key}</span>
                </div>
              </div>

              <div class="tab-ctx-divider" />

              {/* 分组横向 N+1 分屏切换条 */}
              <div class="tab-ctx-split-section">
                <div class="tab-ctx-section-label">移入分屏</div>
                <div class="tab-ctx-split-bar" role="group" aria-label="切换项目分组所在分屏">
                  <For each={paneColumns()}>
                    {(col, idx) => {
                      const isCurrent = () => col.id === gm().ownerColumnId;
                      return (
                        <button
                          type="button"
                          class={["tab-ctx-split-btn", { current: isCurrent() }]}
                          title={isCurrent() ? `当前在第 ${idx() + 1} 屏` : `将整组移至第 ${idx() + 1} 屏`}
                          onClick={() => {
                            const key = gm().group.key;
                            const srcId = gm().ownerColumnId;
                            const targetId = col.id;
                            setGroupCtxMenu(null);
                            if (!isCurrent()) void moveGroupToColumn(key, srcId, targetId);
                          }}
                        >
                          <span>{idx() + 1}</span>
                          <Show when={isCurrent()}><span class="tab-ctx-split-dot" aria-hidden="true" /></Show>
                        </button>
                      );
                    }}
                  </For>
                  <button
                    type="button"
                    class="tab-ctx-split-btn add"
                    disabled={!gm().canMoveGroupToNew}
                    title={gm().canMoveGroupToNew ? `新增第 ${paneColumns().length + 1} 屏并移入整组` : "当前无法再为本组新开分屏"}
                    onClick={() => {
                      const key = gm().group.key;
                      const srcId = gm().ownerColumnId;
                      setGroupCtxMenu(null);
                      void moveGroupToColumn(key, srcId, "new-right");
                    }}
                  >
                    <IconPlus size={12} />
                  </button>
                </div>
              </div>

              <div class="tab-ctx-divider" />

              <button
                type="button"
                class="ctx-item"
                onClick={() => {
                  const key = gm().group.key;
                  setGroupCtxMenu(null);
                  toggleTabGroupCollapsed(key);
                }}
              >
                <IconChevron size={13} open={!gm().group.collapsed} />
                {gm().group.collapsed ? "展开分组" : "折叠分组"}
              </button>

              <Show when={gm().isRealDir}>
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const key = gm().group.key;
                    const targetColId = gm().ownerColumnId;
                    setGroupCtxMenu(null);
                    setBotPanel(false);
                    openNewSessionForProject(key, targetColId);
                  }}
                >
                  <IconPlus size={13} />
                  在此项目新建会话
                </button>
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const key = gm().group.key;
                    const targetColId = gm().ownerColumnId;
                    setGroupCtxMenu(null);
                    void createTerminalThread(key, undefined, undefined, undefined, targetColId).catch((e) => showToast(String(e)));
                  }}
                >
                  <IconTerminal size={13} />
                  在此项目新建终端
                </button>
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const key = gm().group.key;
                    setGroupCtxMenu(null);
                    openAllSessionsModal("all", key);
                  }}
                >
                  <IconLayers size={13} />
                  查看此项目全部会话
                </button>
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const key = gm().group.key;
                    setGroupCtxMenu(null);
                    void api.openInExplorer(key).catch((e) => showToast(String(e)));
                  }}
                >
                  <IconFolder size={13} />
                  在资源管理器打开目录
                </button>
              </Show>

              <div class="tab-ctx-divider" />

              <button
                type="button"
                class="ctx-item"
                disabled={!gm().hasOtherGroups}
                onClick={() => {
                  const key = gm().group.key;
                  const srcId = gm().ownerColumnId;
                  setGroupCtxMenu(null);
                  void closeOtherTabGroups(key, srcId);
                }}
              >
                <IconX size={13} />
                关闭其它分组标签
              </button>
              <button
                type="button"
                class="ctx-item danger-soft"
                onClick={() => {
                  const key = gm().group.key;
                  const srcId = gm().ownerColumnId;
                  setGroupCtxMenu(null);
                  void closeTabGroup(key, srcId);
                }}
              >
                <IconX size={13} />
                关闭分组内全部标签
              </button>
            </div>
          </Portal>
        )}
      </Show>

      {/* Chrome 风格单标签右键菜单（含横向 N+1 分屏切换条） */}
      <Show when={ctxMeta()}>
        {(m) => (
          <Portal>
            <Show when={mobileTabMenu()}>
              <button type="button" class="mobile-scrim tab-menu-scrim" aria-label="收起标签操作"
                onClick={() => setCtxMenu(null)} />
            </Show>
            <div
              class="ctx-menu tab-ctx-menu"
              style={{ left: `${m().x}px`, top: `${m().y}px` }}
              role="menu"
              onMouseDown={(e) => e.stopPropagation()}
            >
              <div class="tab-ctx-summary">
                <div class="tab-ctx-summary-top">
                  <ThreadKindIcon thread={m().root} size={14} />
                  <span class="tab-ctx-summary-title">{m().root.title || "未命名会话"}</span>
                  <span class="tab-ctx-summary-badge">{m().badge.label}</span>
                </div>
                <div class="tab-ctx-summary-meta" title={m().pKey}>
                  <span class="tab-ctx-dot" style={{ background: m().projectColor }} />
                  <span class="tab-ctx-path">{m().pKey}</span>
                </div>
                <div class="tab-ctx-summary-tags">
                  <Show when={m().root.worktree?.branch}>
                    <span class="tab-ctx-tag">
                      <IconGitBranch size={10} />
                      {m().root.worktree?.branch}
                    </span>
                  </Show>
                  <Show when={!m().root.terminalThread && m().root.model}>
                    <span class="tab-ctx-tag">{m().root.model}</span>
                  </Show>
                  <Show when={m().activeBridge?.kind === "chat" && (m().activeBridge?.worldlineCount ?? 0) > 0}>
                    <span class="tab-ctx-tag">时间线 {m().activeBridge?.worldlineCount}</span>
                  </Show>
                  <Show when={m().activeBridge?.tokensLabel}>
                    <span class="tab-ctx-tag">{m().activeBridge?.tokensLabel}</span>
                  </Show>
                  <Show when={m().status.phaseLabel !== "空闲"}>
                    <span class={["tab-ctx-tag", { running: m().status.running, waiting: m().status.waiting, error: m().status.error }]}>
                      {m().status.phaseLabel}
                    </span>
                  </Show>
                </div>
              </div>

              <div class="tab-ctx-divider" />

              {/* 标签横向 N+1 分屏位置切换条：[ 1 ● ] [ 2 ] [ 3 ] [ + ] */}
              <div class="tab-ctx-split-section" style={{ display: hostWindowTabs() ? "none" : undefined }}>
                <div class="tab-ctx-section-label">分屏位置</div>
                <div class="tab-ctx-split-bar" role="group" aria-label="切换标签所在分屏">
                  <For each={paneColumns()}>
                    {(col, idx) => {
                      const isCurrent = () => col.id === m().ownerColumnId;
                      const colActiveMeta = () => col.activeTabId ? threadById().get(col.activeTabId) : undefined;
                      const tip = () => isCurrent()
                        ? `当前在第 ${idx() + 1} 屏`
                        : `移至第 ${idx() + 1} 屏${colActiveMeta() ? `（当前：${colActiveMeta()!.title || "未命名会话"}）` : "（新会话页）"}`;
                      return (
                        <button
                          type="button"
                          class={["tab-ctx-split-btn", { current: isCurrent() }]}
                          title={tip()}
                          onClick={() => {
                            const id = m().root.id;
                            const targetId = col.id;
                            setCtxMenu(null);
                            if (!isCurrent()) void moveTabToColumn(id, targetId);
                            else void activateTab(id, { columnId: targetId });
                          }}
                        >
                          <span>{idx() + 1}</span>
                          <Show when={isCurrent()}><span class="tab-ctx-split-dot" aria-hidden="true" /></Show>
                        </button>
                      );
                    }}
                  </For>
                  <button
                    type="button"
                    class="tab-ctx-split-btn add"
                    disabled={!m().splitNew.allowed}
                    title={m().splitNew.allowed ? `新增第 ${paneColumns().length + 1} 屏并移入此标签` : m().splitNew.reason}
                    onClick={() => {
                      const id = m().root.id;
                      const anchorId = m().ownerColumnId ?? colId();
                      setCtxMenu(null);
                      void splitColumn({ anchorColumnId: anchorId, side: "right", moveTabId: id });
                    }}
                  >
                    <IconPlus size={12} />
                  </button>
                </div>
              </div>

              <Show when={m().status.members.length > 1}>
                <div class="tab-ctx-divider" />
                <div class="tab-ctx-section-label">Stage 与子 Agent ({m().status.members.length})</div>
                <div class="tab-ctx-stages">
                  <For each={m().status.members}>
                    {(member) => (
                      <button
                        type="button"
                        class={["ctx-item", "tab-ctx-stage-item", { active: state.currentId === member.id }]}
                        onClick={() => {
                          setCtxMenu(null);
                          void activateTab(member.id, { exactThread: true, columnId: colId() });
                        }}
                      >
                        <span class={["tab-ctx-stage-dot", { running: !!state.running[member.id], subagent: !!member.subagent }]} />
                        <span class="tab-ctx-stage-name">{stageDisplayLabel(member, m().root.id)}</span>
                        <Show when={(state.unreadTurns[member.id] ?? 0) > 0}>
                          <span class="tab-ctx-stage-unread">{state.unreadTurns[member.id]}</span>
                        </Show>
                      </button>
                    )}
                  </For>
                </div>
              </Show>

              <div class="tab-ctx-divider" />

              <button type="button" class="ctx-item" onClick={() => startRename(m().root)}>
                <IconPencil size={13} />
                重命名会话
              </button>
              <Show when={!hostWindowTabs() || hostTabSession()}>
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const id = m().root.id;
                    setCtxMenu(null);
                    togglePinTab(id);
                  }}
                >
                  <IconPin size={13} filled={m().pinned} />
                  {m().pinned ? "取消固定标签" : "固定标签"}
                </button>
              </Show>
              <Show when={hostTabSession()}>
                <For each={[-1, 1]}>
                  {step => {
                    const anchor = () => step < 0 ? m().previous : m().next;
                    return (
                      <button type="button" class="ctx-item"
                        disabled={!anchor() || isTabPinned(anchor()!) !== m().pinned}
                        onClick={() => {
                          const target = anchor();
                          if (target) reorderTabs(m().root.id, target, step > 0);
                          setCtxMenu(null);
                        }}>{step < 0 ? "向前移动标签" : "向后移动标签"}</button>
                    );
                  }}
                </For>
              </Show>
              <Show when={!m().root.roamingRole}>
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const root = m().root;
                    setCtxMenu(null);
                    void toggleStar(root);
                  }}
                >
                  <IconStar size={13} filled={!!m().root.starred} />
                  {m().root.starred ? "取消星标" : "加星标置顶"}
                </button>
              </Show>

              <div class="tab-ctx-divider" />

              <Show when={m().status.running}>
                <button
                  type="button"
                  class="ctx-item danger-soft"
                  onClick={() => {
                    const snap = m();
                    setCtxMenu(null);
                    void (async () => {
                      if (isMobileViewport()) {
                        const ok = await confirm(
                          `停止会话「${snap.root.title || "未命名会话"}」当前正在执行的任务？`,
                          { title: "停止任务", kind: "warning", okLabel: "停止任务", cancelLabel: "取消" },
                        );
                        if (!ok) return;
                      }
                      if (snap.activeBridge?.stopTask) snap.activeBridge.stopTask();
                      else await stopThreadTask(snap.root.id);
                    })();
                  }}
                >
                  <IconStop size={13} />
                  停止当前任务
                </button>
              </Show>

              <Show when={m().activeBridge?.kind === "chat" && m().activeBridge?.canWorldline && m().activeBridge?.toggleWorldline}>
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const toggle = m().activeBridge?.toggleWorldline;
                    setCtxMenu(null);
                    toggle?.();
                  }}
                >
                  <IconStopwatch size={13} />
                  {m().activeBridge?.worldlineOpen ? "收起分支时间线" : "打开分支时间线"}
                  <Show when={(m().activeBridge?.worldlineCount ?? 0) > 0}>
                    <span class="tab-ctx-kbd">{m().activeBridge?.worldlineCount}</span>
                  </Show>
                </button>
              </Show>

              <Show when={m().activeBridge?.canResumeCli && m().activeBridge?.resumeCliSession}>
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const resume = m().activeBridge?.resumeCliSession;
                    setCtxMenu(null);
                    resume?.();
                  }}
                >
                  <IconRefresh size={13} />
                  CLI 会话恢复
                </button>
              </Show>

              <Show when={m().activeBridge?.canShare && m().activeBridge?.openShare}>
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const openShare = m().activeBridge?.openShare;
                    setCtxMenu(null);
                    openShare?.();
                  }}
                >
                  <IconShare size={13} />
                  线索与 Flow 分享
                </button>
              </Show>

              <Show when={m().activeBridge?.canFork && m().activeBridge?.forkSession}>
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const fork = m().activeBridge?.forkSession;
                    setCtxMenu(null);
                    fork?.();
                  }}
                >
                  <IconCopy size={13} />
                  Fork 会话
                </button>
              </Show>

              <Show when={m().activeBridge?.exportSession}>
                <button
                  type="button"
                  class="ctx-item"
                  disabled={m().activeBridge?.exportBusy}
                  onClick={() => {
                    const exp = m().activeBridge?.exportSession;
                    setCtxMenu(null);
                    exp?.();
                  }}
                >
                  <IconDownload size={13} />
                  {m().activeBridge?.exportBusy ? "导出中…" : "导出会话 ZIP"}
                </button>
              </Show>

              <Show when={m().activeBridge?.canRecall && m().activeBridge?.recallSession}>
                <button
                  type="button"
                  class="ctx-item"
                  disabled={m().activeBridge?.recalling}
                  onClick={() => {
                    const recall = m().activeBridge?.recallSession;
                    setCtxMenu(null);
                    recall?.();
                  }}
                >
                  <IconDownload size={13} />
                  {m().activeBridge?.recalling ? "召回中…" : "召回漫游会话"}
                </button>
              </Show>

              <Show when={m().activeBridge?.canToggleWorkspace && m().activeBridge?.toggleWorkspace}>
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const toggle = m().activeBridge?.toggleWorkspace;
                    setCtxMenu(null);
                    toggle?.();
                  }}
                >
                  <IconPanelRight size={13} />
                  {m().activeBridge?.workspaceOpen ? "收起右侧栏（文件与 Git）" : "打开右侧栏（文件与 Git）"}
                </button>
              </Show>

              <Show when={m().dir && m().root.roamingRole !== "guest"}>
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const dir = m().dir;
                    setCtxMenu(null);
                    if (dir) void api.openInTerminal(dir).catch((e) => showToast(String(e)));
                  }}
                >
                  <IconTerminal size={13} />
                  外部终端打开目录
                </button>
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const dir = m().dir;
                    setCtxMenu(null);
                    if (dir) void api.openInExplorer(dir).catch((e) => showToast(String(e)));
                  }}
                >
                  <IconFolder size={13} />
                  资源管理器打开目录
                </button>
              </Show>

              <Show when={isMobileViewport() && hostWindowTabs()?.canClose === true && !m().pinned}>
                <div class="tab-ctx-divider" />
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const id = m().root.id;
                    const ownerId = m().ownerColumnId;
                    setCtxMenu(null);
                    void closeTab(id, { force: true, columnId: ownerId });
                  }}
                >
                  <IconX size={13} />
                  关闭标签
                </button>
              </Show>

              <Show when={!hostWindowTabs()}>
                <div class="tab-ctx-divider" />

                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => {
                    const id = m().root.id;
                    const ownerId = m().ownerColumnId;
                    setCtxMenu(null);
                    void closeTab(id, { force: true, columnId: ownerId });
                  }}
                >
                  <IconX size={13} />
                  关闭标签
                  <span class="tab-ctx-kbd">Ctrl+W</span>
                </button>
                <button
                  type="button"
                  class="ctx-item"
                  disabled={!m().hasOtherUnpinned}
                  onClick={() => {
                    const id = m().root.id;
                    const ownerId = m().ownerColumnId;
                    setCtxMenu(null);
                    void closeOtherTabs(id, ownerId);
                  }}
                >
                  <IconX size={13} />
                  关闭其它标签
                </button>
                <button
                  type="button"
                  class="ctx-item"
                  disabled={!m().hasRightUnpinned}
                  onClick={() => {
                    const id = m().root.id;
                    const ownerId = m().ownerColumnId;
                    setCtxMenu(null);
                    void closeTabsToRight(id, ownerId);
                  }}
                >
                  <IconChevronRight size={13} />
                  关闭右侧标签
                </button>
                <Show when={m().hasClosed}>
                  <button
                    type="button"
                    class="ctx-item"
                    onClick={() => {
                      const ownerId = m().ownerColumnId;
                      setCtxMenu(null);
                      void reopenLastClosedTab(ownerId);
                    }}
                  >
                    <IconUndo size={13} />
                    恢复最近关闭的标签
                    <span class="tab-ctx-kbd">Ctrl+Shift+T</span>
                  </button>
                </Show>
              </Show>

              <div class="tab-ctx-divider" />

              <button
                type="button"
                class="ctx-item danger"
                onClick={() => void confirmDeleteSession(m().root)}
              >
                <IconTrash size={13} />
                删除会话…
              </button>
            </div>
          </Portal>
        )}
      </Show>
    </div>
  );
}
