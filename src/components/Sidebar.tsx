import { getVersion } from "@tauri-apps/api/app";
import { confirm, message } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show, untrack } from "solid-js";
import { Portal, type JSX } from "@solidjs/web";
import { api } from "../ipc";
import {
  activeRailPanel,
  activeTabRootId,
  activateTab,
  chainMembersOf,
  closeRailPanel,
  closeTab,
  isTabOpen,
  isTabPinned,
  normalizeProjectPath,
  openRailPanel,
  projectColor,
  projectKeyForThread,
  projectShortName,
  sessionPanelProjectFilter,
  setSessionPanelProjectFilter,
  stopThreadTask,
  threadChainStatus,
  toggleFolderPanel,
  togglePinTab,
  visibleThreadsList,
} from "../sessionTabsStore";
import { sidebarLayout, setSidebarLayout } from "../sidebarLayout";
import {
  checkAndStageUpdate,
  closeThread,
  createTerminalThread,
  deleteProjectThreads,
  deleteThread,
  markThreadSwitchPointerDown,
  openNewSession,
  openThread,
  runningTaskChains,
  setSearchReveal,
  setState,
  setView,
  showToast,
  state,
} from "../store";
import type { TerminalMenuItem, ThreadMeta, Worktree } from "../types";
import { isScratch } from "../utils";
import { ActivityPanel } from "./ActivityPanel";
import {
  IconBell,
  IconBroadcast,
  IconCalendar,
  IconCheck,
  IconChevron,
  IconClue,
  IconDownload,
  IconFolder,
  IconGear,
  IconMerge,
  IconNovaMark,
  IconPencil,
  IconPin,
  IconPlus,
  IconPrism,
  IconSearch,
  IconStop,
  IconTerminal,
  IconTerminalKind,
  IconTrash,
  IconX,
  ThreadKindIcon,
} from "./icons";
import { ProjectsPanel } from "./ProjectsPanel";
import { titlebarSide } from "./TitleBar";
import { TypewriterText } from "./TypewriterText";

const COLLAPSED_THREAD_LIMIT = 6;
type SearchHit = Awaited<ReturnType<typeof api.searchThreads>>[number];

function fmtTime(ts: number): string {
  const d = new Date(ts);
  const now = new Date();
  return d.toDateString() === now.toDateString()
    ? d.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" })
    : d.toLocaleDateString("zh-CN", { month: "2-digit", day: "2-digit" });
}

function stageChildLabel(thread: ThreadMeta): string {
  if (thread.subagent) return thread.title.replace(/^\[(?:Agent|分身)\]\s*/, "").trim() || "分身";
  const fireJudge = thread.title.match(/^\[Fire\]\s*判断\s+(\d+)/);
  if (fireJudge) return `判断 ${fireJudge[1]}`;
  const fireStage = thread.title.match(/^\[Fire\]\s*阶段\s+(\d+)/);
  if (fireStage) return `阶段 ${fireStage[1]}`;
  return thread.title.replace(/^\[(?:Stage|Fire)\]\s*/, "").trim() || "阶段";
}

function highlightText(text: string, query: string): JSX.Element[] {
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

export function Sidebar(props: {
  onOpenSettings: (tab?: "appearance") => void;
  onOpenUpdate: () => void;
  onOpenInbox: () => void;
}) {
  const [version, setVersion] = createSignal("");
  let updateCheckTimer: number | undefined;
  let updateCheckClick = 0;

  onSettled(() => { void getVersion().then(setVersion); });
  onCleanup(() => {
    updateCheckClick += 1;
    if (updateCheckTimer !== undefined) window.clearTimeout(updateCheckTimer);
  });

  const checkUpdateSilently = () => {
    const click = ++updateCheckClick;
    if (updateCheckTimer !== undefined) window.clearTimeout(updateCheckTimer);
    updateCheckTimer = window.setTimeout(() => {
      updateCheckTimer = undefined;
      if (click !== updateCheckClick) return;
      void checkAndStageUpdate().catch(() => {});
    }, 300);
  };

  // ===== 团队在线状态 =====
  const myToken = () => state.settings?.relayToken ?? "";
  const onlinePeers = createMemo(() => {
    const me = myToken();
    return [...state.peers.filter((p) => p.online)].sort(
      (a, b) => (a.token === me ? -1 : b.token === me ? 1 : 0),
    );
  });
  const onlineCount = createMemo(() => onlinePeers().length);

  // ===== 轨道徽标统计 =====
  const visible = createMemo(() => visibleThreadsList(state.threads));
  const rootThreads = createMemo(() => {
    const all = visible();
    const validIds = new Set(all.map((t) => t.id));
    return all.filter((t) => !t.parentThreadId || !validIds.has(t.parentThreadId));
  });

  const currentProjectKey = createMemo(() => {
    const activeRoot = activeTabRootId();
    if (activeRoot) {
      const t = visible().find((item) => item.id === activeRoot);
      if (t) return projectKeyForThread(visible(), t);
    }
    return state.cwd ? normalizeProjectPath(state.cwd) : "";
  });

  const currentProjectMeta = createMemo(() => {
    const key = currentProjectKey();
    const all = visible();
    const roots = rootThreads();
    if (!key) {
      return {
        key: "",
        name: "全部项目",
        color: "var(--accent)",
        sessionCount: roots.length,
        worktreeCount: new Set(
          roots.map((t) => t.worktree?.path).filter((p): p is string => !!p),
        ).size,
      };
    }
    const matchingRoots = roots.filter((r) => projectKeyForThread(all, r) === key);
    const worktrees = new Set<string>();
    for (const t of matchingRoots) {
      if (t.worktree?.path) worktrees.add(normalizeProjectPath(t.worktree.path));
    }
    for (const p of state.projects) {
      if (p.worktree?.repo && normalizeProjectPath(p.worktree.repo) === key) {
        worktrees.add(normalizeProjectPath(p.path));
      }
    }
    return {
      key,
      name: projectShortName(key),
      color: projectColor(key),
      sessionCount: matchingRoots.length,
      worktreeCount: worktrees.size,
    };
  });

  const chainInfo = createMemo(() => runningTaskChains());
  const completedUnreadCount = createMemo(() => {
    const { active } = chainInfo();
    return visible().reduce(
      (sum, thread) =>
        sum + (!active.has(thread.id) && thread.id !== state.currentId ? (state.unreadTurns[thread.id] ?? 0) : 0),
      0,
    );
  });
  const activityTotalCount = () => chainInfo().rootCount + completedUnreadCount();

  // ===== 主视图切换 =====
  const switchView = (view: typeof state.view) => {
    closeRailPanel();
    setView(view);
    closeThread();
  };

  // ===== 会话面板筛选、搜索、排序与树状态 =====
  const [sessionFilter, setSessionFilter] = createSignal<"all" | "running" | "unread">("all");
  const [groupByProject, setGroupByProject] = createSignal(
    untrack(() => !state.settings?.simpleMode && state.settings?.historyDisplayMode !== "time"),
  );
  const [sessionQuery, setSessionQuery] = createSignal("");
  const [searchHits, setSearchHits] = createSignal<SearchHit[]>([]);
  const [searchDone, setSearchDone] = createSignal(false);
  let searchTimer: number | undefined;
  let searchSeq = 0;
  onCleanup(() => window.clearTimeout(searchTimer));

  const onSessionSearchInput = (value: string) => {
    setSessionQuery(value);
    window.clearTimeout(searchTimer);
    const current = ++searchSeq;
    const trimmed = value.trim();
    if (!trimmed) {
      setSearchHits([]);
      setSearchDone(false);
      return;
    }
    searchTimer = window.setTimeout(() => {
      void api
        .searchThreads(trimmed)
        .catch(() => [])
        .then((hits) => {
          if (current !== searchSeq) return;
          setSearchHits(hits);
          setSearchDone(true);
        });
    }, 200);
  };

  const [expandedGroups, setExpandedGroups] = createSignal<Set<string>>(new Set());
  const [expandedChildren, setExpandedChildren] = createSignal<Record<string, boolean>>({});
  const [renamingId, setRenamingId] = createSignal<string | null>(null);
  const [renameDraft, setRenameDraft] = createSignal("");
  const [deletingGroup, setDeletingGroup] = createSignal<string | null>(null);

  const toggleProjectCollapse = (cwd: string) => {
    const paths = sidebarLayout.collapsedProjects;
    setSidebarLayout({
      collapsedProjects: paths.includes(cwd)
        ? paths.filter((path) => path !== cwd)
        : [...paths, cwd],
    });
  };
  const toggleGroupExpand = (cwd: string) => {
    setExpandedGroups((current) => {
      const next = new Set(current);
      if (next.has(cwd)) next.delete(cwd);
      else next.add(cwd);
      return next;
    });
  };
  const toggleRowChildren = (rootId: string) => {
    setExpandedChildren((prev) => ({ ...prev, [rootId]: !prev[rootId] }));
  };

  const filteredRoots = createMemo(() => {
    // 仅在「会话」管理弹窗打开时计算全量过滤与排序，弹窗关闭时零开销。
    if (activeRailPanel() !== "sessions") return [];
    const all = visible();
    const filter = sessionFilter();
    const projFilter = sessionPanelProjectFilter();
    const q = sessionQuery().trim().toLowerCase();

    return rootThreads()
      .map((root) => {
        const pKey = projectKeyForThread(all, root);
        const st = threadChainStatus(root.id);
        const updatedAt = Math.max(...st.members.map((m) => m.updatedAt));
        return { root, pKey, status: st, updatedAt };
      })
      .filter((entry) => {
        if (projFilter && entry.pKey !== projFilter) return false;
        if (filter === "running" && !entry.status.running && !entry.status.waiting && entry.status.queued === 0) {
          return false;
        }
        if (filter === "unread" && entry.status.unread === 0 && !entry.status.waiting) {
          return false;
        }
        if (q) {
          const titleMatch = entry.status.members.some((m) => (m.title || "").toLowerCase().includes(q));
          const projMatch =
            projectShortName(entry.pKey).toLowerCase().includes(q) ||
            entry.pKey.toLowerCase().includes(q) ||
            (entry.root.worktree?.branch || "").toLowerCase().includes(q);
          if (!titleMatch && !projMatch) return false;
        }
        return true;
      })
      .sort((a, b) => Number(!!b.root.starred) - Number(!!a.root.starred) || b.updatedAt - a.updatedAt);
  });

  const groupedRoots = createMemo(() => {
    const map = new Map<string, ReturnType<typeof filteredRoots>>();
    for (const item of filteredRoots()) {
      const list = map.get(item.pKey) ?? [];
      if (list.length === 0) map.set(item.pKey, list);
      list.push(item);
    }
    return [...map.entries()];
  });

  const startRename = (thread: ThreadMeta) => {
    setRenameDraft(thread.title || "");
    setRenamingId(thread.id);
  };
  const commitRename = async (thread: ThreadMeta) => {
    const next = renameDraft().trim();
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

  const removeThread = async (thread: ThreadMeta) => {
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

  const removeGroup = async (cwd: string, items: ReturnType<typeof filteredRoots>) => {
    const threads = items.flatMap((i) => i.status.members);
    const deletable = threads.filter((t) => !state.running[t.id] && !t.starred);
    const ids = deletable.map((t) => t.id);
    if (ids.length === 0 || deletingGroup()) return;
    const starredCount = threads.filter((t) => t.starred).length;
    const runningCount = threads.filter((t) => !t.starred && state.running[t.id]).length;
    const name = projectShortName(cwd);
    const ok = await confirm(
      `删除「${name}」里的非星标会话？聊天记录将一并删除。${starredCount > 0 ? `${starredCount} 个星标会话会保留。` : ""}${runningCount > 0 ? "运行中的会话会保留。" : ""}`,
      { title: "批量删除会话", kind: "warning" },
    );
    if (!ok) return;
    setDeletingGroup(cwd);
    try {
      await deleteProjectThreads(ids);
    } finally {
      setDeletingGroup(null);
    }
  };

  // ===== 右键菜单 & worktree 合并弹框 =====
  const [menu, setMenu] = createSignal<{ x: number; y: number; path: string; remote: boolean } | null>(null);
  const [tmenu, setTmenu] = createSignal<{ x: number; y: number; id: string; wt: Worktree; running: boolean } | null>(null);
  const closeMenus = () => { setMenu(null); setTmenu(null); };
  const customTerminalMenus = () =>
    (state.settings?.terminalMenuItems ?? []).filter((item) => item.name.trim().length > 0);
  const extraMenuHeight = () => customTerminalMenus().length * 32;
  const openNewTerminal = (path: string, preset?: TerminalMenuItem) => {
    closeMenus();
    closeRailPanel();
    void createTerminalThread(path, preset).catch((error) => {
      void message(String(error), { kind: "error" });
    });
  };

  const [mergeFor, setMergeFor] = createSignal<{ id: string; wt: Worktree } | null>(null);
  const [mergeBranches, setMergeBranches] = createSignal<string[]>([]);
  const [mergeTarget, setMergeTarget] = createSignal("");
  const [merging, setMerging] = createSignal(false);

  const openMergeModal = async (id: string, wt: Worktree) => {
    closeMenus();
    try {
      const bl = await api.listBranches(wt.repo);
      const list = bl.branches.filter((b) => b !== wt.branch);
      if (list.length === 0) {
        void message("仓库里没有其它分支可作为合并目标。", { kind: "info" });
        return;
      }
      setMergeBranches(list);
      setMergeTarget(list.includes(bl.current) ? bl.current : list[0]);
      setMergeFor({ id, wt });
    } catch (e) {
      void message(String(e), { kind: "error" });
    }
  };

  const doMerge = async () => {
    const m = mergeFor();
    const target = mergeTarget();
    if (!m || !target || merging()) return;
    setMerging(true);
    try {
      const r = await api.mergeWorktreeThread(m.id, target);
      setMergeFor(null);
      if (r === "merged") {
        void message(`已将分支 ${m.wt.branch} 合并到 ${target}。`, { kind: "info" });
      } else {
        await openThread(m.id);
        void message(
          `合并到 ${target} 出现冲突，已交给该会话的 AI 自动解决并完成合并，请在会话中关注进展。`,
          { kind: "warning" },
        );
      }
    } catch (e) {
      void message(String(e), { kind: "error" });
    } finally {
      setMerging(false);
    }
  };

  // ===== Folder 居中管理对话框的键盘上下键导航（项目 / 会话 / 活动通用） =====
  let folderModalRef: HTMLDivElement | undefined;
  let selectedNavEl: HTMLElement | null = null;
  let navSyncScheduled = false;

  const getFolderNavItems = (): HTMLElement[] =>
    folderModalRef ? Array.from(folderModalRef.querySelectorAll<HTMLElement>("[data-folder-nav-item]")) : [];

  const clearFolderNavSelection = () => {
    if (selectedNavEl) {
      selectedNavEl.classList.remove("kbd-selected");
      selectedNavEl.removeAttribute("data-kbd-selected");
      selectedNavEl = null;
    }
  };

  const selectFolderNavElement = (el: HTMLElement | null, scroll = false) => {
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

  const syncFolderNavSelection = (resetToFirst = false) => {
    const items = getFolderNavItems();
    if (items.length === 0) {
      clearFolderNavSelection();
      return;
    }
    if (!resetToFirst && selectedNavEl && selectedNavEl.isConnected && items.includes(selectedNavEl)) {
      selectFolderNavElement(selectedNavEl, false);
      return;
    }
    selectFolderNavElement(items[0], false);
  };

  const scheduleFolderNavSync = (resetToFirst = false) => {
    if (resetToFirst) {
      navSyncScheduled = false;
      queueMicrotask(() => syncFolderNavSelection(true));
      return;
    }
    if (navSyncScheduled) return;
    navSyncScheduled = true;
    queueMicrotask(() => {
      navSyncScheduled = false;
      syncFolderNavSelection(false);
    });
  };

  const moveFolderNavSelection = (delta: 1 | -1) => {
    const items = getFolderNavItems();
    if (items.length === 0) {
      clearFolderNavSelection();
      return;
    }
    const curIdx = selectedNavEl ? items.indexOf(selectedNavEl) : -1;
    const nextIdx =
      curIdx < 0
        ? delta > 0
          ? 0
          : items.length - 1
        : (curIdx + delta + items.length) % items.length;
    selectFolderNavElement(items[nextIdx], true);
  };

  createEffect(
    () => activeRailPanel(),
    (panel) => {
      if (!panel) {
        clearFolderNavSelection();
        return;
      }
      let disposed = false;
      let observer: MutationObserver | undefined;
      let userMovedBeforeInit = false;
      const onInit = () => {
        if (disposed) return;
        const modal = folderModalRef;
        if (!modal) return;
        const searchInput = modal.querySelector<HTMLInputElement>(".rail-panel-search input");
        if (searchInput) {
          searchInput.focus({ preventScroll: true });
        } else {
          modal.focus({ preventScroll: true });
        }
        syncFolderNavSelection(!userMovedBeforeInit);
        observer = new MutationObserver(() => scheduleFolderNavSync(false));
        observer.observe(modal, { childList: true, subtree: true });
      };
      queueMicrotask(() => {
        if (disposed) return;
        if (folderModalRef) {
          onInit();
        } else {
          window.requestAnimationFrame(onInit);
        }
      });
      return () => {
        disposed = true;
        userMovedBeforeInit = true;
        observer?.disconnect();
      };
    },
  );

  // 点击外部关闭右键菜单，按 Escape 关闭菜单或项目/会话管理对话框，按 ↑/↓/Enter 快速选择条目
  onSettled(() => {
    const onDocDown = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (!target?.closest(".ctx-menu")) closeMenus();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (menu() || tmenu()) {
          closeMenus();
        } else if (activeRailPanel() && !mergeFor()) {
          closeRailPanel();
        }
        return;
      }
      if (!activeRailPanel() || mergeFor() || menu() || tmenu() || renamingId()) return;
      if (e.isComposing || e.ctrlKey || e.metaKey || e.altKey) return;

      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        const items = getFolderNavItems();
        if (items.length === 0) return;
        e.preventDefault();
        e.stopPropagation();
        moveFolderNavSelection(e.key === "ArrowDown" ? 1 : -1);
        return;
      }

      if (e.key === "Enter" && !e.shiftKey) {
        const activeEl = document.activeElement as HTMLElement | null;
        if (
          activeEl &&
          folderModalRef?.contains(activeEl) &&
          activeEl.tagName === "BUTTON" &&
          !activeEl.hasAttribute("data-folder-nav-item")
        ) {
          return;
        }
        const target =
          selectedNavEl && selectedNavEl.isConnected
            ? selectedNavEl
            : getFolderNavItems()[0] ?? null;
        if (!target) return;
        e.preventDefault();
        e.stopPropagation();
        target.click();
      }
    };
    document.addEventListener("mousedown", onDocDown);
    document.addEventListener("keydown", onKey, true);
    return () => {
      document.removeEventListener("mousedown", onDocDown);
      document.removeEventListener("keydown", onKey, true);
    };
  });

  // ===== 单条会话行（支持 Stage/子 Agent 折叠徽标、重命名、固定、关闭标签、停止与删除） =====
  const renderSessionRow = (
    item: ReturnType<typeof filteredRoots>[number],
    showProjectLabel: boolean,
  ) => {
    const t = item.root;
    const st = () => threadChainStatus(t.id);
    const active = () => activeTabRootId() === t.id;
    const opened = () => isTabOpen(t.id);
    const pinned = () => isTabPinned(t.id);
    const childMembers = () => st().members.filter((m) => m.id !== t.id);
    const childrenExpanded = () => !!expandedChildren()[t.id];
    const isRenaming = () => renamingId() === t.id;
    const dreaming = () => !st().running && st().members.some((m) => !!state.dreaming[m.id]);

    return (
      <div class="session-panel-row-wrap">
        <div
          data-folder-nav-item="true"
          class={[
            "thread-item",
            "session-panel-item",
            {
              active: active(),
              opened: opened(),
              starred: !!t.starred,
              running: st().running,
              waiting: st().waiting,
            },
          ]}
          onPointerDown={() => markThreadSwitchPointerDown()}
          onClick={() => {
            if (isRenaming()) return;
            void activateTab(t.id, { closeOverlay: true });
          }}
          onContextMenu={(e) => {
            e.preventDefault();
            if (t.worktree?.path) {
              setTmenu({
                x: Math.min(e.clientX, window.innerWidth - 200),
                y: Math.min(e.clientY, Math.max(8, window.innerHeight - 160 - extraMenuHeight())),
                id: t.id,
                wt: t.worktree,
                running: st().running,
              });
            } else {
              setMenu({
                x: Math.min(e.clientX, window.innerWidth - 180),
                y: Math.min(e.clientY, Math.max(8, window.innerHeight - 130 - extraMenuHeight())),
                path: t.cwd,
                remote: t.roamingRole === "guest",
              });
            }
          }}
        >
          <span class="session-panel-icon-wrap">
            <ThreadKindIcon thread={t} size={14} />
            <Show when={st().unread > 0}>
              <span class="thread-unread-badge">{st().unread > 9 ? "9+" : st().unread}</span>
            </Show>
          </span>

          <span class="thread-content">
            <Show
              when={!isRenaming()}
              fallback={
                <input
                  class="session-panel-rename-input"
                  value={renameDraft()}
                  onClick={(e) => e.stopPropagation()}
                  onInput={(e) => setRenameDraft(e.currentTarget.value)}
                  onBlur={() => void commitRename(t)}
                  onKeyDown={(e) => {
                    e.stopPropagation();
                    if (e.key === "Enter") void commitRename(t);
                    if (e.key === "Escape") setRenamingId(null);
                  }}
                  ref={(el) => queueMicrotask(() => { el.focus(); el.select(); })}
                />
              }
            >
              <TypewriterText
                class="thread-title"
                text={t.title || "未命名会话"}
                title={t.title || "未命名会话"}
                animate={!!state.titleTyping[t.id]}
              />
            </Show>
            <Show when={showProjectLabel || t.worktree?.branch || childMembers().length > 0}>
              <span class="session-panel-submeta">
                <Show when={showProjectLabel}>
                  <span class="session-panel-proj-chip" style={{ "--tab-project-color": projectColor(item.pKey) }}>
                    <span class="session-panel-proj-dot" />
                    {projectShortName(item.pKey)}
                  </span>
                </Show>
                <Show when={t.worktree?.branch}>
                  <span class="thread-worktree">⎇ {t.worktree!.branch}</span>
                </Show>
                <Show when={childMembers().length > 0}>
                  <button
                    type="button"
                    class={["session-panel-stage-pill", { expanded: childrenExpanded() }]}
                    title="展开/收起 Stage 与子 Agent"
                    onClick={(e) => {
                      e.stopPropagation();
                      toggleRowChildren(t.id);
                    }}
                  >
                    <IconChevron size={10} open={childrenExpanded()} />
                    {st().stageCount > 0 ? `${st().stageCount} 阶段` : ""}
                    {st().stageCount > 0 && st().subagentCount > 0 ? "·" : ""}
                    {st().subagentCount > 0 ? `${st().subagentCount} 分身` : ""}
                  </button>
                </Show>
                <Show when={pinned()}>
                  <span class="session-panel-tag-flag" title="已固定标签">固定</span>
                </Show>
                <Show when={opened() && !pinned()}>
                  <span class="session-panel-tag-flag opened" title="已在顶部标签栏打开">标签</span>
                </Show>
              </span>
            </Show>
          </span>

          <div class="session-panel-row-right">
            <Show
              when={st().running}
              fallback={
                <Show when={st().waiting} fallback={
                  <Show when={dreaming()} fallback={<span class="thread-time">{fmtTime(item.updatedAt)}</span>}>
                    <span class="thread-dreaming thread-time-loading" title="正在整理记忆">
                      <span>z</span><span>z</span><span>z</span>
                    </span>
                  </Show>
                }>
                  <span class="session-panel-waiting-dot" title="等待确认" />
                </Show>
              }
            >
              <span class="spinner thread-time-loading" title="运行中" />
            </Show>
          </div>

          {/* 悬停操作按钮：重命名 / 固定 / 关闭标签 / 停止 / 删除 */}
          <div class="session-panel-row-actions" onClick={(e) => e.stopPropagation()}>
            <Show when={st().running}>
              <button
                type="button"
                class="session-row-act danger"
                title="停止任务"
                onClick={() => void stopThreadTask(t.id)}
              >
                <IconStop size={11} />
              </button>
            </Show>
            <button
              type="button"
              class={["session-row-act", { active: pinned() }]}
              title={pinned() ? "取消固定标签" : "固定到标签栏"}
              onClick={() => togglePinTab(t.id)}
            >
              <IconPin size={11} filled={pinned()} />
            </button>
            <button
              type="button"
              class="session-row-act"
              title="重命名"
              onClick={() => startRename(t)}
            >
              <IconPencil size={11} />
            </button>
            <Show when={opened()}>
              <button
                type="button"
                class="session-row-act"
                title="关闭标签（保留会话）"
                onClick={() => void closeTab(t.id, { force: true })}
              >
                <IconX size={11} />
              </button>
            </Show>
            <button
              type="button"
              class="session-row-act danger"
              title="删除会话"
              onClick={() => void removeThread(t)}
            >
              <IconTrash size={11} />
            </button>
          </div>
        </div>

        {/* 展开的 Stage / 子 Agent 子节点列表 */}
        <Show when={childMembers().length > 0 && childrenExpanded()}>
          <div class="session-panel-children">
            <For each={childMembers()}>
              {(child) => (
                <button
                  type="button"
                  data-folder-nav-item="true"
                  class={[
                    "session-panel-child",
                    {
                      active: state.currentId === child.id,
                      running: !!state.running[child.id],
                      subagent: !!child.subagent,
                    },
                  ]}
                  onClick={() => void activateTab(child.id, { exactThread: true, closeOverlay: true })}
                >
                  <span class="session-panel-child-mark">└</span>
                  <span class="session-panel-child-title">{stageChildLabel(child)}</span>
                  <Show when={child.subagent}>
                    <span class="session-panel-child-tag">分身</span>
                  </Show>
                  <Show when={state.running[child.id]}>
                    <span class="spinner tiny" />
                  </Show>
                  <Show when={(state.unreadTurns[child.id] ?? 0) > 0 && state.currentId !== child.id}>
                    <span class="session-panel-child-unread">{state.unreadTurns[child.id]}</span>
                  </Show>
                </button>
              )}
            </For>
          </div>
        </Show>
      </div>
    );
  };

  return (
    <div class={["sidebar-shell", "rail-only", { "panel-open": !!activeRailPanel() }]}>
      {/* 标题栏左上角 52px：仅放置 Nova 图标（悬停可看版本号、检查更新及团队在线成员） */}
      <Show when={titlebarSide()} keyed>
        {(mount) => (
          <Portal mount={mount}>
            <div class="rail-brand-wrap">
              <button
                type="button"
                class="rail-brand-btn"
                title={version() ? `Nova v${version()} · 点击返回首页` : "Nova"}
                aria-label="Nova 主页"
                onClick={() => {
                  closeRailPanel();
                  openNewSession();
                }}
              >
                <IconNovaMark size={19} class="brand-icon" />
                <Show when={state.relay.enabled && state.relay.connected}>
                  <span class="rail-brand-online-dot" aria-hidden="true" />
                </Show>
              </button>
              <div class="rail-brand-pop">
                <div class="rail-brand-pop-head">
                  <strong>Nova</strong>
                  <Show when={version()}>
                    <button
                      type="button"
                      class="rail-brand-version-btn"
                      title="点击静默检查更新"
                      onClick={checkUpdateSilently}
                    >
                      v{version()}
                    </button>
                  </Show>
                </div>
                <Show when={state.relay.enabled}>
                  <div class="rail-brand-pop-section">
                    <div class="rail-brand-pop-sub">
                      <IconBroadcast size={12} />
                      {state.relay.connected ? `本群组在线 · ${onlineCount()} 人` : "团队中转站未连接"}
                    </div>
                    <Show when={state.relay.connected && onlinePeers().length > 0}>
                      <div class="rail-brand-peers">
                        <For each={onlinePeers()}>
                          {(p) => {
                            const pv = () => (p.token === myToken() ? version() || p.version : p.version)?.trim();
                            return (
                              <div class="relay-pop-peer" title={p.name}>
                                <span class="relay-pop-dot" />
                                <span class="relay-pop-name">{p.name}</span>
                                <Show when={p.token === myToken()}>
                                  <span class="relay-pop-me">我</span>
                                </Show>
                                <span class="relay-pop-version">{pv() ? `v${pv()}` : "未上报"}</span>
                              </div>
                            );
                          }}
                        </For>
                      </div>
                    </Show>
                  </div>
                </Show>
              </div>
            </div>
          </Portal>
        )}
      </Show>

      {/* ===== 左侧 52px 窄图标轨道（四组结构：顶部品牌与工作区操作 / 中部会话与视图 / 底部工具） ===== */}
      <nav class="sidebar-rail" aria-label="快捷导航">
        {/* 组 1：顶部动作（新建会话、统一的项目与会话入口） */}
        <div class="sidebar-rail-group">
          <button
            type="button"
            class="rail-btn"
            title="新建会话 (Ctrl+T)"
            aria-label="新建会话"
            onClick={() => {
              closeRailPanel();
              openNewSession();
            }}
          >
            <IconPlus size={18} />
          </button>

          <button
            type="button"
            class={[
              "rail-btn",
              "rail-project-btn",
              { active: activeRailPanel() === "projects" || activeRailPanel() === "sessions" },
            ]}
            style={{ "--rail-project-color": currentProjectMeta().color }}
            title={
              currentProjectMeta().key
                ? `项目与会话管理 (Ctrl+P)\n当前项目：${currentProjectMeta().name}（${currentProjectMeta().sessionCount} 个会话）\n${currentProjectMeta().key}${currentProjectMeta().worktreeCount > 0 ? `\nWorktree：${currentProjectMeta().worktreeCount}` : ""}`
                : `项目与会话管理 (Ctrl+P)\n共 ${currentProjectMeta().sessionCount} 个会话`
            }
            aria-label="项目与会话"
            aria-expanded={activeRailPanel() === "projects" || activeRailPanel() === "sessions" ? "true" : "false"}
            onClick={() => toggleFolderPanel()}
          >
            <IconFolder size={18} />
            <span class="rail-project-color-dot" aria-hidden="true" />
          </button>
        </div>

        <div class="sidebar-rail-divider" aria-hidden="true" />

        {/* 组 2：中部视图（日程、知识图谱） */}
        <div class="sidebar-rail-group">
          <button
            type="button"
            class={["rail-btn", { active: !state.currentId && state.view === "schedule" }]}
            title="日程表"
            aria-label="日程表"
            onClick={() => switchView("schedule")}
          >
            <IconCalendar size={18} />
          </button>

          <Show when={state.settings?.knowledgeGraphEnabled}>
            <button
              type="button"
              class={["rail-btn", { active: !state.currentId && (state.view === "knowledge" || state.view === "jianpu") }]}
              title="知识图谱"
              aria-label="知识图谱"
              onClick={() => switchView("knowledge")}
            >
              <IconClue size={18} />
            </button>
          </Show>
        </div>

        <div class="sidebar-rail-spacer" />
        <div class="sidebar-rail-divider" aria-hidden="true" />

        {/* 组 3：底部工具（收件箱、更新、外观、设置） */}
        <div class="sidebar-rail-group">
          <Show when={state.inbox.length > 0 || state.relay.enabled}>
            <button
              type="button"
              class="rail-btn"
              title={state.inbox.length > 0 ? `收件箱（${state.inbox.length} 条未处理）` : "收件箱"}
              aria-label="收件箱"
              onClick={() => {
                closeRailPanel();
                props.onOpenInbox();
              }}
            >
              <IconBell size={18} />
              <Show when={state.inbox.length > 0}>
                <span class="sidebar-rail-dot" />
              </Show>
            </button>
          </Show>

          <Show when={state.update?.staged || state.updateStaging}>
            <button
              type="button"
              class="rail-btn"
              title={state.updateStaging ? "正在下载新版本…" : "版本更新已就绪"}
              aria-label="版本更新"
              onClick={() => {
                closeRailPanel();
                props.onOpenUpdate();
              }}
            >
              <Show when={state.updateStaging} fallback={<IconDownload size={18} />}>
                <span class="spinner small" />
              </Show>
            </button>
          </Show>

          <button
            type="button"
            class="rail-btn"
            title="外观"
            aria-label="外观"
            onClick={() => {
              closeRailPanel();
              props.onOpenSettings("appearance");
            }}
          >
            <IconPrism size={18} />
          </button>

          <button
            type="button"
            class="rail-btn"
            title="设置"
            aria-label="设置"
            onClick={() => {
              closeRailPanel();
              props.onOpenSettings();
            }}
          >
            <IconGear size={18} />
          </button>
        </div>
      </nav>

      {/* ===== 居中管理对话框（点击左侧 Folder / Ctrl+P 弹出，支持 ↑↓ 选择与 Enter 打开） ===== */}
      <Show when={activeRailPanel()}>
        <Portal>
          <div
            class="modal-backdrop folder-manager-backdrop"
            onMouseDown={(e) => {
              if (e.target === e.currentTarget && !mergeFor()) closeRailPanel();
            }}
          >
            <div
              id="main-sidebar"
              ref={folderModalRef}
              tabindex={-1}
              class="modal folder-manager-modal"
              role="dialog"
              aria-modal="true"
              aria-label="项目与会话管理"
              onMouseDown={(e) => e.stopPropagation()}
              onInput={(e) => {
                if ((e.target as HTMLElement | null)?.closest(".rail-panel-search")) {
                  scheduleFolderNavSync(true);
                }
              }}
              onMouseMove={(e) => {
                const navEl = (e.target as HTMLElement | null)?.closest<HTMLElement>("[data-folder-nav-item]");
                if (navEl && navEl !== selectedNavEl && folderModalRef?.contains(navEl)) {
                  selectFolderNavElement(navEl, false);
                }
              }}
            >
              <div class="rail-panel-header">
                <div class="rail-panel-tabs" role="tablist">
                  <button
                    type="button"
                    role="tab"
                    aria-selected={activeRailPanel() === "projects" ? "true" : "false"}
                    class={["rail-panel-tab", { active: activeRailPanel() === "projects" }]}
                    onClick={() => openRailPanel("projects")}
                  >
                    项目
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={activeRailPanel() === "sessions" ? "true" : "false"}
                    class={["rail-panel-tab", { active: activeRailPanel() === "sessions" }]}
                    onClick={() => openRailPanel("sessions")}
                  >
                    会话
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={activeRailPanel() === "activity" ? "true" : "false"}
                    class={["rail-panel-tab", { active: activeRailPanel() === "activity" }]}
                    onClick={() => openRailPanel("activity")}
                  >
                    活动
                    <Show when={activityTotalCount() > 0}>
                      <span class="rail-panel-tab-badge">{activityTotalCount()}</span>
                    </Show>
                  </button>
                </div>
                <div class="folder-manager-head-right">
                  <span class="folder-manager-esc-hint">↑↓ 选择 · Enter 打开 · Esc 关闭</span>
                  <button
                    type="button"
                    class="rail-panel-close"
                    title="关闭对话框 (Esc)"
                    aria-label="关闭对话框"
                    onClick={closeRailPanel}
                  >
                    <IconX size={15} />
                  </button>
                </div>
              </div>

          <Show when={activeRailPanel() === "projects"}>
            <ProjectsPanel />
          </Show>

          <Show when={activeRailPanel() === "activity"}>
            <ActivityPanel />
          </Show>

          <Show when={activeRailPanel() === "sessions"}>
            <div class="rail-panel-body sessions-panel">
              <div class="rail-panel-toolbar">
                <label class="rail-panel-search">
                  <IconSearch size={13} />
                  <input
                    type="search"
                    placeholder="搜索标题、提问和回复…"
                    value={sessionQuery()}
                    onInput={(e) => onSessionSearchInput(e.currentTarget.value)}
                  />
                </label>
                <button
                  type="button"
                  class="rail-panel-tool-btn"
                  title="新建会话"
                  onClick={() => {
                    closeRailPanel();
                    openNewSession();
                  }}
                >
                  <IconPlus size={13} />
                </button>
              </div>

              <div class="rail-panel-filter-row">
                <button
                  type="button"
                  class={["rail-filter-pill", { active: sessionFilter() === "all" }]}
                  onClick={() => setSessionFilter("all")}
                >
                  全部
                </button>
                <button
                  type="button"
                  class={["rail-filter-pill", { active: sessionFilter() === "running" }]}
                  onClick={() => setSessionFilter("running")}
                >
                  运行中
                </button>
                <button
                  type="button"
                  class={["rail-filter-pill", { active: sessionFilter() === "unread" }]}
                  onClick={() => setSessionFilter("unread")}
                >
                  未读
                </button>
                <span class="rail-filter-spacer" />
                <button
                  type="button"
                  class="rail-sort-toggle"
                  title={groupByProject() ? "当前按项目分组，点击切换为按最近使用排序" : "当前按最近使用排序，点击切换为按项目分组"}
                  onClick={() => setGroupByProject((v) => !v)}
                >
                  {groupByProject() ? "按项目" : "按最近"}
                </button>
              </div>

              <Show when={sessionPanelProjectFilter()}>
                {(projPath) => (
                  <div class="rail-project-filter-bar">
                    <span class="rail-project-filter-dot" style={{ background: projectColor(projPath()) }} />
                    <span class="rail-project-filter-name" title={projPath()}>
                      仅看项目：{projectShortName(projPath())}
                    </span>
                    <button
                      type="button"
                      class="rail-project-filter-clear"
                      title="清除项目筛选"
                      onClick={() => setSessionPanelProjectFilter(null)}
                    >
                      <IconX size={11} />
                    </button>
                  </div>
                )}
              </Show>

              <div class="rail-panel-scroll thread-list">
                {/* 文本搜索命中片段（搜提问与回复） */}
                <Show when={sessionQuery().trim() && searchHits().length > 0}>
                  <div class="session-panel-hits">
                    <div class="rail-panel-section-title">正文命中 ({searchHits().length})</div>
                    <For each={searchHits().slice(0, 12)}>
                      {(hit) => {
                        const meta = () => visible().find((t) => t.id === hit.threadId);
                        return (
                          <div class="session-panel-hit-group">
                            <button
                              type="button"
                              data-folder-nav-item="true"
                              class="session-panel-hit-title"
                              onClick={() => {
                                const q = sessionQuery().trim();
                                closeRailPanel();
                                void activateTab(hit.threadId, { exactThread: true }).then(() => {
                                  if (hit.hits[0]?.itemId != null) {
                                    setSearchReveal({ threadId: hit.threadId, itemId: hit.hits[0].itemId, query: q });
                                  }
                                });
                              }}
                            >
                              <Show when={meta()}>{(m) => <ThreadKindIcon thread={m()} size={12} />}</Show>
                              <span class="session-panel-hit-name">
                                {hit.titleHit
                                  ? highlightText(meta()?.title || "未命名会话", sessionQuery().trim())
                                  : meta()?.title || "未命名会话"}
                              </span>
                              <Show when={hit.total > 0}>
                                <span class="session-panel-hit-count">{hit.total}</span>
                              </Show>
                            </button>
                            <For each={hit.hits.slice(0, 2)}>
                              {(sn) => (
                                <button
                                  type="button"
                                  data-folder-nav-item="true"
                                  class="session-panel-hit-snippet"
                                  onClick={() => {
                                    const q = sessionQuery().trim();
                                    closeRailPanel();
                                    void activateTab(hit.threadId, { exactThread: true }).then(() => {
                                      setSearchReveal({ threadId: hit.threadId, itemId: sn.itemId, query: q });
                                    });
                                  }}
                                >
                                  {highlightText(sn.snippet, sessionQuery().trim())}
                                </button>
                              )}
                            </For>
                          </div>
                        );
                      }}
                    </For>
                  </div>
                </Show>

                <Show
                  when={filteredRoots().length > 0}
                  fallback={
                    <Show when={!sessionQuery().trim() || (searchDone() && searchHits().length === 0)}>
                      <div class="thread-empty">
                        {sessionQuery().trim() ? "没有匹配的会话" : "暂无符合条件的会话"}
                      </div>
                    </Show>
                  }
                >
                  <Show
                    when={groupByProject() && !sessionPanelProjectFilter()}
                    fallback={
                      <For each={filteredRoots()}>
                        {(item) => renderSessionRow(item, true)}
                      </For>
                    }
                  >
                    <For each={groupedRoots()}>
                      {([cwd, items]) => {
                        const guestThread = () => items.find((i) => i.root.roamingRole === "guest")?.root;
                        const isRemote = () => !!guestThread();
                        const peerName = () => guestThread()?.roamingPeerName ?? "";
                        const projectCollapsed = () => sidebarLayout.collapsedProjects.includes(cwd);
                        const expanded = () => expandedGroups().has(cwd) || !!sessionQuery().trim();
                        const collapsible = () => items.length > COLLAPSED_THREAD_LIMIT;
                        const visibleItems = () =>
                          collapsible() && !expanded() ? items.slice(0, COLLAPSED_THREAD_LIMIT) : items;

                        return (
                          <div class="thread-group">
                            <div
                              class="group-label"
                              title={
                                isRemote()
                                  ? `${peerName()} 的目录（漫游，只读）\n${cwd}`
                                  : `${cwd}\n右键：新终端 / 打开终端 / 资源管理器`
                              }
                              onContextMenu={(e) => {
                                e.preventDefault();
                                setMenu({
                                  x: Math.min(e.clientX, window.innerWidth - 180),
                                  y: Math.min(e.clientY, Math.max(8, window.innerHeight - 130 - extraMenuHeight())),
                                  path: cwd,
                                  remote: isRemote(),
                                });
                              }}
                            >
                              <button
                                type="button"
                                class="group-project-toggle"
                                aria-expanded={!projectCollapsed() ? "true" : "false"}
                                onClick={() => toggleProjectCollapse(cwd)}
                              >
                                <span
                                  class="group-project-dot"
                                  style={{ background: projectColor(cwd) }}
                                />
                                <span class="group-name">
                                  {isScratch(cwd) ? "临时会话" : projectShortName(cwd)}
                                </span>
                                <Show when={isRemote()}>
                                  <span class="group-roam">@{peerName()}</span>
                                </Show>
                                <span class="group-count">{items.length}</span>
                                <IconChevron size={12} open={!projectCollapsed()} />
                              </button>
                              <button
                                type="button"
                                class="group-delete"
                                title="删除该文件夹里的非星标会话"
                                disabled={
                                  deletingGroup() === cwd ||
                                  items.every((i) => i.status.running || i.root.starred)
                                }
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void removeGroup(cwd, items);
                                }}
                              >
                                <IconTrash size={12} />
                              </button>
                            </div>

                            <Show when={!projectCollapsed()}>
                              <For each={visibleItems()}>
                                {(item) => renderSessionRow(item, false)}
                              </For>
                              <Show when={collapsible()}>
                                <button
                                  type="button"
                                  data-folder-nav-item="true"
                                  class={["thread-group-toggle", { expanded: expanded() }]}
                                  onClick={() => toggleGroupExpand(cwd)}
                                >
                                  <IconChevron size={13} open={expanded()} />
                                  <span>
                                    {expanded() ? "收起" : `展开其余 ${items.length - COLLAPSED_THREAD_LIMIT} 个会话`}
                                  </span>
                                </button>
                              </Show>
                            </Show>
                          </div>
                        );
                      }}
                    </For>
                  </Show>
                </Show>
              </div>
            </div>
          </Show>
            </div>
          </div>
        </Portal>
      </Show>

      {/* worktree 会话右键菜单 */}
      <Show when={tmenu()}>
        <Portal>
          <div class="ctx-menu" style={{ left: `${tmenu()!.x}px`, top: `${tmenu()!.y}px` }}>
            <button type="button" class="ctx-item" onClick={() => openNewTerminal(tmenu()!.wt.path)}>
              <IconTerminal size={13} />
              新终端
            </button>
            <For each={customTerminalMenus()}>
              {(item) => (
                <button
                  type="button"
                  class="ctx-item"
                  onClick={() => openNewTerminal(tmenu()!.wt.path, item)}
                >
                  <IconTerminalKind
                    kind={item.mode}
                    size={13}
                    class={item.mode && item.mode !== "command" ? `cli-icon ${item.mode}-cli` : undefined}
                  />
                  {item.name.trim()}
                </button>
              )}
            </For>
            <Show
              when={!tmenu()!.running}
              fallback={<div class="ctx-note">会话正在运行，停止后才能合并</div>}
            >
              <button
                type="button"
                class="ctx-item"
                onClick={() => void openMergeModal(tmenu()!.id, tmenu()!.wt)}
              >
                <IconMerge size={13} />
                合并到分支…
              </button>
            </Show>
            <button
              type="button"
              class="ctx-item"
              onClick={() => {
                void api.openInTerminal(tmenu()!.wt.path).catch((e) => showToast(String(e)));
                closeMenus();
              }}
            >
              <IconTerminal size={13} />
              在终端中打开 worktree
            </button>
            <button
              type="button"
              class="ctx-item"
              onClick={() => {
                void api.openInExplorer(tmenu()!.wt.path).catch((e) => showToast(String(e)));
                closeMenus();
              }}
            >
              <IconFolder size={13} />
              在资源管理器中打开 worktree
            </button>
          </div>
        </Portal>
      </Show>

      {/* 文件夹右键菜单 */}
      <Show when={menu()}>
        <Portal>
          <div class="ctx-menu" style={{ left: `${menu()!.x}px`, top: `${menu()!.y}px` }}>
            <Show when={!menu()!.remote} fallback={<div class="ctx-note">队友的目录，无法在本机操作</div>}>
              <button type="button" class="ctx-item" onClick={() => openNewTerminal(menu()!.path)}>
                <IconTerminal size={13} />
                新终端
              </button>
              <For each={customTerminalMenus()}>
                {(item) => (
                  <button
                    type="button"
                    class="ctx-item"
                    onClick={() => openNewTerminal(menu()!.path, item)}
                  >
                    <IconTerminalKind
                    kind={item.mode}
                    size={13}
                    class={item.mode && item.mode !== "command" ? `cli-icon ${item.mode}-cli` : undefined}
                  />
                    {item.name.trim()}
                  </button>
                )}
              </For>
              <button
                type="button"
                class="ctx-item"
                onClick={() => {
                  void api.openInTerminal(menu()!.path).catch((e) => showToast(String(e)));
                  closeMenus();
                }}
              >
                <IconTerminal size={13} />
                在终端中打开
              </button>
              <button
                type="button"
                class="ctx-item"
                onClick={() => {
                  void api.openInExplorer(menu()!.path).catch((e) => showToast(String(e)));
                  closeMenus();
                }}
              >
                <IconFolder size={13} />
                在资源管理器中打开
              </button>
            </Show>
          </div>
        </Portal>
      </Show>

      {/* 合并 worktree 分支模态框 */}
      <Show when={mergeFor()}>
        <Portal>
          <div class="modal-backdrop" onClick={() => !merging() && setMergeFor(null)}>
            <div class="modal merge-modal" onClick={(e) => e.stopPropagation()}>
              <div class="modal-head">
                <span>合并分支</span>
                <button class="icon-btn" disabled={merging()} onClick={() => setMergeFor(null)}>
                  <IconX size={16} />
                </button>
              </div>
              <div class="modal-body">
                <div class="merge-desc">
                  把 worktree 分支 <b>⎇ {mergeFor()!.wt.branch}</b> 合并到：
                </div>
                <div class="merge-branches">
                  <For each={mergeBranches()}>
                    {(b) => (
                      <button
                        class={["merge-branch", { on: mergeTarget() === b }]}
                        disabled={merging()}
                        onClick={() => setMergeTarget(b)}
                      >
                        <span class="merge-branch-name">⎇ {b}</span>
                        <Show when={mergeTarget() === b}>
                          <IconCheck size={13} />
                        </Show>
                      </button>
                    )}
                  </For>
                </div>
                <div class="merge-hint">
                  合并前请确认 worktree 里的改动都已提交。若合并产生冲突，会自动交给该会话的 AI
                  解决并完成合并提交。
                </div>
              </div>
              <div class="modal-foot">
                <button class="btn secondary" disabled={merging()} onClick={() => setMergeFor(null)}>
                  取消
                </button>
                <button class="btn primary" disabled={merging() || !mergeTarget()} onClick={() => void doMerge()}>
                  <Show when={merging()} fallback={<IconMerge size={14} />}>
                    <span class="spinner small" />
                  </Show>
                  合并
                </button>
              </div>
            </div>
          </div>
        </Portal>
      </Show>
    </div>
  );
}
