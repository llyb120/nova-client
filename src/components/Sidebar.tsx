import { getVersion } from "@tauri-apps/api/app";
import { confirm, message } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { Portal } from "@solidjs/web";
import { titlebarSide, titlebarTabs } from "./TitleBar";
import { api } from "../ipc";
import { chainGroupAnchor, latestFireStage } from "../threadDisplay";
import type { TerminalMenuItem, ThreadMeta, Worktree } from "../types";
import {
  checkAndStageUpdate,
  chainUnreadTurns,
  closeThread,
  createTerminalThread,
  deleteProjectThreads,
  deleteThread,
  markThreadSwitchPointerDown,
  openNewSession,
  openThread,
  runningTaskChains,
  setTheme,
  setUnreadTurns,
  setView,
  state,
} from "../store";
import { isSidebarCollapsed as collapsed, setSidebarCollapsed as setCollapsed, sidebarLayout, setSidebarLayout } from "../sidebarLayout";
import { closeMobileNav, isMobileViewport, mobileNavOpen } from "../responsive";
import { SessionSearchModal } from "./SessionSearchModal";
import { isScratch, scratchParent, threadBadgeInfo } from "../utils";
import { getThemeMeta, isConanTheme, isGujianTheme, isNanyuanTheme, isNyankoTheme, isZhaolieTheme, nextTheme } from "../themes";
import {
  IconBell,
  IconBlueprint,
  IconBroadcast,
  IconCalendar,
  IconChat,
  IconCheck,
  IconClue,
  IconChevron,
  IconChevronLeft,
  IconDownload,
  IconFolder,
  IconGear,
  IconHaibaraSnow,
  IconKidHat,
  IconLogo,
  IconAntigravity,
  IconAntigravityCli,
  IconDevinCli,
  IconLyra,
  IconMerge,
  IconNanyuanMoon,
  IconNyankoCat,
  IconNovaMark,
  IconOldSword,
  IconPlus,
  IconPrism,
  IconSearch,
  IconStarlight,
  IconTerminal,
  IconTrash,
  IconTrophy,
  IconTwinSwords,
  IconX,
} from "./icons";
import { TypewriterText } from "./TypewriterText";

const COLLAPSED_THREAD_LIMIT = 5;

function basename(p: string) {
  return p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || p;
}

function groupName(cwd: string): string {
  return isScratch(cwd) ? "临时会话" : basename(cwd);
}

function fmtTime(ts: number): string {
  const d = new Date(ts);
  const now = new Date();
  const sameDay = d.toDateString() === now.toDateString();
  if (sameDay) {
    return d.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" });
  }
  return d.toLocaleDateString("zh-CN", { month: "2-digit", day: "2-digit" });
}

export function Sidebar(props: {
  onOpenSettings: () => void;
  onOpenAchievements: () => void;
  onOpenUpdate: () => void;
  onOpenInbox: () => void;
}) {
  const [hovered, setHovered] = createSignal(false);
  let hoverTimer: number | undefined;
  const cancelHover = () => {
    window.clearTimeout(hoverTimer);
    hoverTimer = undefined;
  };
  const scheduleHover = () => {
    if (!collapsed() || hovered() || hoverTimer !== undefined) return;
    hoverTimer = window.setTimeout(() => {
      hoverTimer = undefined;
      setHovered(true);
    }, 180);
  };
  onCleanup(cancelHover);
  const [keyboardFocus, setKeyboardFocus] = createSignal(false);
  const sidebarOpen = () => (
    isMobileViewport()
      ? mobileNavOpen()
      : (!collapsed() || hovered() || keyboardFocus() || !!menu() || !!tmenu() || !!mergeFor())
  );
  let drawerTouchStart: { x: number; y: number } | null = null;
  const onDrawerTouchStart = (event: TouchEvent) => {
    if (!isMobileViewport() || !mobileNavOpen() || event.touches.length !== 1) return;
    drawerTouchStart = { x: event.touches[0].clientX, y: event.touches[0].clientY };
  };
  const onDrawerTouchEnd = (event: TouchEvent) => {
    if (!drawerTouchStart || event.changedTouches.length !== 1) {
      drawerTouchStart = null;
      return;
    }
    const dx = event.changedTouches[0].clientX - drawerTouchStart.x;
    const dy = event.changedTouches[0].clientY - drawerTouchStart.y;
    drawerTouchStart = null;
    if (dx < -56 && Math.abs(dx) > Math.abs(dy) * 1.4) {
      closeMobileNav();
    }
  };
  const [version, setVersion] = createSignal("");
  const [versionButton, setVersionButton] = createSignal<HTMLButtonElement>();
  createEffect(versionButton, button => {
    const spacer = button?.closest(".brand")?.querySelector(".brand-spacer");
    if (!button || !spacer) return;
    // 只使用 spacer 的空白，显隐不参与布局，避免临界宽度反复切换。
    const sync = () => button.classList.toggle("is-inline",
      button.getBoundingClientRect().right <= spacer.getBoundingClientRect().right);
    const observer = new ResizeObserver(sync);
    observer.observe(spacer);
    observer.observe(button);
    sync();
    return () => observer.disconnect();
  });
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
      void checkAndStageUpdate().catch(() => {
        // 静默检查失败不打断当前操作。
      });
    }, 300);
  };

  const myToken = () => state.settings?.relayToken ?? "";
  // 本群组在线名单（含自己）：服务端已按群组过滤；自己置顶，渲染时标注「我」。
  const onlinePeers = createMemo(() => {
    const me = myToken();
    return [...state.peers.filter((p) => p.online)].sort(
      (a, b) => (a.token === me ? -1 : b.token === me ? 1 : 0),
    );
  });
  const onlineCount = createMemo(() => onlinePeers().length);
  // 主区域切换
  const switchView = (view: typeof state.view) => {
    setView(view);
    closeThread();
    closeMobileNav();
  };
  const openHome = () => {
    openNewSession();
    closeMobileNav();
  };
  const currentThemeMeta = () => getThemeMeta(state.theme);
  const upcomingThemeId = () => nextTheme(state.theme, state.settings?.relayToken);
  const upcomingThemeMeta = () => getThemeMeta(upcomingThemeId());

  // 运行中任务链（含父子接力整条链）：整链的忙碌态与「正在运行的任务数」徽标沿用这套口径。
  const chainInfo = createMemo(() => runningTaskChains());
  const completedUnreadCount = createMemo(() => {
    const { active } = chainInfo();
    return state.threads.reduce((sum, thread) =>
      sum + (!thread.experienceThread && !thread.employeeThread && !active.has(thread.id) && thread.id !== state.currentId
        ? (state.unreadTurns[thread.id] ?? 0) : 0), 0);
  });
  const railCount = () => chainInfo().rootCount + completedUnreadCount();

  // 只在会话树变化时重建索引，切换选中项不再让每行扫描全部历史。
  const childrenById = createMemo(() => {
    const children = new Map<string, ThreadMeta[]>();
    for (const thread of state.threads) {
      if (!thread.parentThreadId) continue;
      const siblings = children.get(thread.parentThreadId) ?? [];
      siblings.push(thread);
      children.set(thread.parentThreadId, siblings);
    }
    return children;
  });
  const threadOf = (id: string) => state.threads.find((item) => item.id === id);

  const [searchOpen, setSearchOpen] = createSignal(false);
  const openHistoryThread = async (id: string) => {
    closeMobileNav();
    setView("home");
    // 打开时若链上仍有其它阶段未读，仅消费一条未读（聚合徽标 -1）；本 stage 自身清零。
    if (state.unreadTurns[id] && chainUnreadTurns(threadOf(id)) > 1) {
      setUnreadTurns(id, Math.max((state.unreadTurns[id] ?? 1) - 1, 0));
    }
    await openThread(id);
  };

  // 按目录分组。worktree 会话的 cwd 是 uuid 工作目录，不适合展示/分组：
  // 归到源仓库组，用分支 badge 区分。（guest 漫游会话仍按对方目录分组。）
  const groupByCwd = (threads: typeof state.threads) => {
    const map = new Map<string, typeof state.threads>();
    const rawKey = (t: ThreadMeta) =>
      t.worktree?.path
        ? t.worktree.repo
        : isScratch(t.cwd)
          ? scratchParent(t.cwd)
          : t.cwd;
    // 子会话无论是否在 worktree/新 cwd 中执行，都归到链根所在分组；
    // 锚点必须一路取到最高祖先（chainGroupAnchor），只看直接父级会让多级
    // stage 链里 cwd 被中途切换的孙子会话裂到另一组、被当作链根单独显示。
    for (const t of threads) {
      const key = rawKey(chainGroupAnchor(threads, t))
        .replace(/^\\\\\?\\UNC\\/i, "\\\\")
        .replace(/^\\\\\?\\/, "");
      const list = map.get(key) ?? [];
      if (list.length === 0) map.set(key, list);
      list.push(t);
    }
    return [...map.entries()];
  };

  const currentGroups = createMemo(() => {
    return groupByCwd(state.threads.filter((t) => !t.experienceThread && !t.employeeThread));
  });

  type ThreadTreeRow = {
    thread: ThreadMeta;
    child: boolean;
    childCount: number;
    mergedChild?: ThreadMeta;
    chainUpdatedAt?: number;
  };
  const threadTreeRows = (threads: ThreadMeta[]): ThreadTreeRow[] => {
    const byId = new Map(threads.map((t) => [t.id, t]));
    const children = new Map<string, ThreadMeta[]>();
    for (const thread of threads) {
      if (!thread.parentThreadId || !byId.has(thread.parentThreadId)) continue;
      const list = children.get(thread.parentThreadId) ?? [];
      list.push(thread);
      children.set(thread.parentThreadId, list);
    }
    const descendants = (rootId: string) => {
      const result: ThreadMeta[] = [];
      const pending = [...(children.get(rootId) ?? [])];
      while (pending.length > 0) {
        const thread = pending.shift()!;
        result.push(thread);
        pending.push(...(children.get(thread.id) ?? []));
      }
      return result;
    };
    // 左侧每条任务链只显示根会话；各阶段由会话右侧的 Stage 导航切换。
    const rows = threads
      .filter((thread) => !thread.parentThreadId || !byId.has(thread.parentThreadId))
      .map((thread) => ({
        thread,
        child: false,
        childCount: 0,
        chainUpdatedAt: Math.max(
          thread.updatedAt,
          ...descendants(thread.id).map((item) => item.updatedAt),
        ),
      }));
    rows.sort((a, b) => b.chainUpdatedAt - a.chainUpdatedAt);
    return rows;
  };
  const showHistoryByTime = () => !!state.settings?.simpleMode || state.settings?.historyDisplayMode === "time";
  const timeRows = createMemo(() => {
    const effectiveUpdatedAt = (row: ThreadTreeRow) =>
      row.chainUpdatedAt ?? Math.max(row.thread.updatedAt, row.mergedChild?.updatedAt ?? 0);
    return currentGroups()
      .flatMap(([cwd, threads]) =>
        threadTreeRows(threads).map((row) => ({ ...row, cwd })),
      )
      .sort((a, b) => effectiveUpdatedAt(b) - effectiveUpdatedAt(a));
  });

  const descendantCount = (id: string) => {
    let count = 0;
    const seen = new Set<string>([id]);
    let changed = true;
    while (changed) {
      changed = false;
      for (const t of state.threads) {
        if (t.parentThreadId && seen.has(t.parentThreadId) && !seen.has(t.id)) {
          seen.add(t.id);
          count += 1;
          changed = true;
        }
      }
    }
    return count;
  };

  const remove = async (id: string, title: string) => {
    const isTerminal = !!threadOf(id)?.terminalThread;
    const childCount = descendantCount(id);
    const ok = await confirm(
      isTerminal
        ? `删除终端会话「${title}」？其中的终端进程将被结束。${childCount > 0 ? `\n\n该任务下的 ${childCount} 个阶段会话也会一起删除。` : ""}`
        : `删除会话「${title}」？聊天记录将一并删除。${childCount > 0 ? `\n\n该任务下的 ${childCount} 个阶段会话也会一起删除。` : ""}`,
      {
      title: isTerminal ? "删除终端会话" : "删除会话",
      kind: "warning",
      },
    );
    if (ok) await deleteThread(id);
  };

  const [deletingGroup, setDeletingGroup] = createSignal<string | null>(null);
  const toggleProject = (cwd: string) => {
    const paths = sidebarLayout.collapsedProjects;
    setSidebarLayout({
      collapsedProjects: paths.includes(cwd)
        ? paths.filter((path) => path !== cwd)
        : [...paths, cwd],
    });
  };
  const [expandedGroups, setExpandedGroups] = createSignal<Set<string>>(new Set());
  const toggleGroup = (cwd: string) => {
    setExpandedGroups((current) => {
      const next = new Set(current);
      if (next.has(cwd)) next.delete(cwd);
      else next.add(cwd);
      return next;
    });
  };
  const removeGroup = async (cwd: string, threads: typeof state.threads) => {
    const deletable = threads.filter((t) => !state.running[t.id] && !t.starred);
    const ids = deletable.map((t) => t.id);
    if (ids.length === 0 || deletingGroup()) return;
    const starredCount = threads.filter((t) => t.starred).length;
    const runningCount = threads.filter((t) => !t.starred && state.running[t.id]).length;
    const name = groupName(cwd);
    const ok = await confirm(
      `删除「${name}」里的非星标会话？聊天记录将一并删除。${starredCount > 0 ? `${starredCount} 个星标会话会保留。` : ""}${runningCount > 0 ? "运行中的会话会保留。" : ""}`,
      {
        title: "批量删除会话",
        kind: "warning",
      },
    );
    if (!ok) return;
    setDeletingGroup(cwd);
    try {
      await deleteProjectThreads(ids);
    } finally {
      setDeletingGroup(null);
    }
  };

  // 文件夹右键菜单（打开终端/资源管理器）
  const [menu, setMenu] = createSignal<{
    x: number;
    y: number;
    path: string;
    remote: boolean;
  } | null>(null);
  // worktree 会话右键菜单（合并到分支等）
  const [tmenu, setTmenu] = createSignal<{
    x: number;
    y: number;
    id: string;
    wt: Worktree;
    running: boolean;
  } | null>(null);
  const closeMenu = () => {
    setMenu(null);
    setTmenu(null);
  };
  const customTerminalMenus = () =>
    (state.settings?.terminalMenuItems ?? []).filter((item) => item.name.trim().length > 0);
  const extraMenuHeight = () => customTerminalMenus().length * 32;
  const openNewTerminal = (path: string, preset?: TerminalMenuItem) => {
    closeMenu();
    void createTerminalThread(path, preset).catch((error) => {
      void message(String(error), { kind: "error" });
    });
  };
  const onDocDown = (e: MouseEvent) => {
    if (!(e.target as HTMLElement).closest(".ctx-menu")) closeMenu();
  };
  const onKey = (e: KeyboardEvent) => {
    if (e.key === "Escape") closeMenu();
  };
  document.addEventListener("mousedown", onDocDown);
  document.addEventListener("keydown", onKey);
  onCleanup(() => {
    document.removeEventListener("mousedown", onDocDown);
    document.removeEventListener("keydown", onKey);
  });

  // ===== worktree 会话：合并到指定分支（冲突交给该会话的 AI 自动解决）=====
  const [mergeFor, setMergeFor] = createSignal<{ id: string; wt: Worktree } | null>(null);
  const [mergeBranches, setMergeBranches] = createSignal<string[]>([]);
  const [mergeTarget, setMergeTarget] = createSignal("");
  const [merging, setMerging] = createSignal(false);

  const openMergeModal = async (id: string, wt: Worktree) => {
    closeMenu();
    try {
      const bl = await api.listBranches(wt.repo);
      const list = bl.branches.filter((b) => b !== wt.branch);
      if (list.length === 0) {
        void message("仓库里没有其它分支可作为合并目标。", { kind: "info" });
        return;
      }
      setMergeBranches(list);
      // 默认目标：主仓库当前检出的分支（最常见的「合回主线」场景）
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
        // 有冲突：现场已交给该会话的 AI，打开会话让用户旁观处理进展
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

  // 单条会话行渲染。
  const ThreadRow = (props: {
    thread: (typeof state.threads)[number];
    child?: boolean;
    childCount?: number;
    mergedChild?: ThreadMeta;
    historyProject?: string;
  }) => {
    const t = props.thread;
    const activeThread = () => props.mergedChild ?? t;
    const activeBadge = () => threadBadgeInfo(activeThread());
    const chainThreads = createMemo(() => {
      const children = childrenById();
      const ids = new Set<string>([t.id]);
      const chain = [t];
      for (let i = 0; i < chain.length; i++) {
        for (const child of children.get(chain[i].id) ?? []) {
          if (ids.has(child.id)) continue;
          ids.add(child.id);
          chain.push(child);
        }
      }
      return chain;
    });
    const running = () => chainThreads().some((thread) => !!state.running[thread.id]);
    const dreaming = () => !running() && chainThreads().some((thread) => !!state.dreaming[thread.id]);
    // 链上任一会话有未读的新轮次结论 → 在会话行右侧显示未读数
    const unreadCount = () =>
      active()
        ? 0
        : chainThreads().reduce((sum, thread) => sum + (state.unreadTurns[thread.id] ?? 0), 0);
    const active = () => !!state.currentId && chainThreads().some((thread) => thread.id === state.currentId);
    const title = () => props.mergedChild?.title ?? t.title;
    const updatedAt = () => Math.max(...chainThreads().map((thread) => thread.updatedAt));
    return (
      <div
        class={["thread-item", {
          active: active(),
          "history-time": !!props.historyProject,
          child: !!props.child,
          parent: (props.childCount ?? 0) > 0,
          starred: !!(t.starred || props.mergedChild?.starred),
        }]}
        onPointerDown={() => markThreadSwitchPointerDown()}
        onClick={() =>
          void openHistoryThread(
            latestFireStage(
              state.threads,
              t,
              (id) => !!state.running[id],
              (id) => state.unreadTurns[id] ?? 0,
              "running",
            )?.id ?? activeThread().id,
          )
        }
        onContextMenu={(e) => {
          e.preventDefault();
          const thread = activeThread();
          if (thread.worktree?.path) {
            setTmenu({
              x: Math.min(e.clientX, window.innerWidth - 200),
              y: Math.min(e.clientY, Math.max(8, window.innerHeight - 160 - extraMenuHeight())),
              id: thread.id,
              wt: thread.worktree,
              running: running(),
            });
          } else {
            setMenu({
              x: Math.min(e.clientX, window.innerWidth - 180),
              y: Math.min(e.clientY, Math.max(8, window.innerHeight - 130 - extraMenuHeight())),
              path: thread.cwd,
              remote: thread.roamingRole === "guest",
            });
          }
        }}
      >
        <Show when={props.child}>
          <span class="thread-tree-mark" title="属于上方预检会话">
            └
          </span>
        </Show>
        <Show when={activeThread().terminalThread} fallback={
          <Show when={["lyra", "antigravity"].includes(activeThread().agentKind)}>
            <span class={`thread-agent ${activeThread().agentKind} thread-agent-logo`} title={activeThread().agentKind === "lyra" ? "Lyra" : "Antigravity ACP"}>
              <Show when={activeThread().agentKind === "lyra"} fallback={<IconAntigravity size={15} />}><IconLyra size={15} /></Show>
              <Show when={unreadCount() > 0}>
                <span class="thread-unread-badge">{unreadCount() > 9 ? "9+" : unreadCount()}</span>
              </Show>
            </span>
          </Show>
        }>
          <span class={`thread-agent ${activeBadge().cls} thread-agent-logo`} title={activeBadge().title}>
            <Show
              when={activeBadge().cliKind === "antigravity"}
              fallback={
                <Show when={activeBadge().cliKind === "devin"} fallback={<IconTerminal size={13} />}>
                  <IconDevinCli size={15} />
                </Show>
              }
            >
              <IconAntigravityCli size={15} />
            </Show>
            <Show when={unreadCount() > 0}>
              <span class="thread-unread-badge">{unreadCount() > 9 ? "9+" : unreadCount()}</span>
            </Show>
          </span>
        </Show>
        <span class="thread-content">
          <TypewriterText
            class="thread-title"
            text={title()}
            title={title()}
            animate={state.titleTyping[t.id] || !!(props.mergedChild && state.titleTyping[props.mergedChild.id])}
          />
          <Show when={props.historyProject}>
            <span
              class="thread-history-meta"
              title={
                activeThread().terminalThread
                  ? `项目：${props.historyProject}\n类型：${activeBadge().title}`
                  : `项目：${props.historyProject}\n模型：${activeThread().model || "默认模型"}`
              }
            >
              {props.historyProject} · {activeThread().terminalThread ? activeBadge().label : (activeThread().model || "默认模型")}
            </span>
          </Show>
        </span>
        <Show when={activeThread().worktree}>
          <span
            class="thread-worktree"
            title={`在 worktree 中执行 · 分支：${activeThread().worktree!.branch}`}
          >
            ⎇ {activeThread().worktree!.branch}
          </span>
        </Show>
        <Show when={(props.childCount ?? 0) > 0}>
          <span class="thread-tree-badge" title={`该预检会话下有 ${props.childCount} 个开发子会话`}>
            预检 · {props.childCount}
          </span>
        </Show>
        <Show when={!state.settings?.simpleMode && activeThread().autoScene && !activeThread().employeeThread}>
          <span class="agent-badge auto-mode-badge" title="自动模式会话：可按任务切换场景模型，失败时切换备用模型">
            自动
          </span>
        </Show>
        <Show when={activeThread().scheduledTaskId}>
          <span
            class="thread-scheduled"
            title={activeThread().scheduledTaskName ? `定时任务：${activeThread().scheduledTaskName}` : "由日程定时任务自动启动"}
          >
            定时
          </span>
        </Show>
        <Show when={t.ephemeral}>
          <span class="thread-ephemeral" title="临时会话：程序关闭时自动删除">
            临时
          </span>
        </Show>
        <Show when={unreadCount() > 0 && !activeThread().terminalThread && !["lyra", "antigravity"].includes(activeThread().agentKind)}>
          <span class="thread-unread-badge">
            {unreadCount() > 9 ? "9+" : unreadCount()}
          </span>
        </Show>
        <Show when={running()} fallback={
          <Show when={dreaming()} fallback={<span class="thread-time">{fmtTime(updatedAt())}</span>}>
            <span class="thread-dreaming thread-time-loading" title="正在整理记忆" aria-hidden="true">
              <span>z</span><span>z</span><span>z</span>
            </span>
          </Show>
        }>
          <span class="spinner thread-time-loading" title="运行中" />
        </Show>
        <button
          class="thread-delete"
          title="删除会话"
          onClick={(e) => {
            e.stopPropagation();
            void remove(t.id, title());
          }}
        >
          <IconTrash size={13} />
        </button>
      </div>
    );
  };

  return (
    <div
      class={["sidebar-shell", { collapsed: !isMobileViewport() && collapsed(), "is-open": sidebarOpen(), "mobile-drawer": isMobileViewport() }]}
      onPointerLeave={() => { if (!isMobileViewport()) { cancelHover(); setHovered(false); } }}
    >
      <Show when={isMobileViewport() && mobileNavOpen()}>
        <div class="mobile-drawer-backdrop" aria-hidden="true" onClick={closeMobileNav} />
      </Show>
      <Show when={!isMobileViewport() && collapsed()}>
        <nav class="sidebar-rail" aria-label="快捷导航"
          onPointerMove={(e) => {
            // 快速移入可能跳过窄边；空白区域都可展开，快捷按钮仍独立操作。
            const button = (e.target as Element).closest("button");
            if (!button || button.classList.contains("sidebar-rail-list")) scheduleHover();
            else cancelHover();
          }}>
          <button
            class="sidebar-rail-pin"
            title="固定展开侧边栏"
            aria-label="固定展开侧边栏"
            aria-controls="main-sidebar"
            aria-expanded={sidebarOpen() ? "true" : "false"}
            onClick={() => {
              cancelHover();
              setCollapsed(false);
              setHovered(false);
              setKeyboardFocus(false);
            }}
          >
            <IconChevron size={18} />
          </button>
          <button title="新对话" aria-label="新对话" onClick={openHome}><IconPlus size={18} /></button>
          <button
            class={{ active: !state.currentId && state.view === "schedule" }}
            title="日程表"
            aria-label="日程表"
            onClick={() => switchView("schedule")}
          >
            <IconCalendar size={18} />
          </button>
          <button class="sidebar-rail-list"
            title={`会话列表（悬停展开）\n运行中：${chainInfo().rootCount}\n已完成未读：${completedUnreadCount()}`}
            aria-label="会话列表" aria-controls="main-sidebar"
            aria-expanded={sidebarOpen() ? "true" : "false"} onClick={() => { cancelHover(); setHovered(true); }}>
            <IconFolder size={18} />
            <Show when={railCount() > 0}>
              <span class={["sidebar-rail-count", { running: chainInfo().rootCount > 0, unread: completedUnreadCount() > 0 }]}
                aria-label={`运行中：${chainInfo().rootCount}，已完成未读：${completedUnreadCount()}`}>
                <span class="sidebar-rail-count-number">{railCount() > 99 ? "99+" : railCount()}</span>
              </span>
            </Show>
          </button>
          <div class="sidebar-rail-spacer" />
          <Show when={state.inbox.length > 0}>
            <button title="收件箱" aria-label="收件箱" onClick={props.onOpenInbox}>
              <IconBell size={18} /><span class="sidebar-rail-dot" />
            </button>
          </Show>
          <Show when={state.update?.staged || state.updateStaging}>
            <button title="版本更新" aria-label="版本更新" onClick={props.onOpenUpdate}><IconDownload size={18} /></button>
          </Show>
          <button title="成就" aria-label="成就" onClick={props.onOpenAchievements}>
            <IconTrophy size={18} />
            <Show when={state.unseenAchievementIds.length > 0}><span class="sidebar-rail-dot" /></Show>
          </button>
          <button title="设置" aria-label="设置" onClick={props.onOpenSettings}><IconGear size={18} /></button>
        </nav>
      </Show>
    <aside
      id="main-sidebar"
      class="sidebar"
      inert={!sidebarOpen()}
      onPointerEnter={() => { if (!isMobileViewport()) setHovered(true); }}
      onTouchStart={onDrawerTouchStart}
      onTouchEnd={onDrawerTouchEnd}
      onFocusIn={(e) => { if (!isMobileViewport()) setKeyboardFocus(e.target.matches(":focus-visible")); }}
      onFocusOut={(e) => {
        if (!isMobileViewport() && !e.currentTarget.contains(e.relatedTarget as Node | null)) setKeyboardFocus(false);
      }}
    >
      <div class="sidebar-head">
        <Show when={isMobileViewport()}>
          <div class="mobile-sidebar-head">
            <div class="mobile-sidebar-brand">
              <IconNovaMark size={20} class="brand-icon" />
              <span class="brand-name">Nova</span>
              <Show when={version()}>
                <span class="mobile-sidebar-version">v{version()}</span>
              </Show>
              <span class="brand-spacer" />
              <Show when={state.inbox.length > 0}>
                <button
                  type="button"
                  class="head-badge alert"
                  title={`收到 ${state.inbox.length} 个 Flow`}
                  onClick={() => { closeMobileNav(); props.onOpenInbox(); }}
                >
                  <IconBell size={14} />
                  <span class="badge-count">{state.inbox.length}</span>
                </button>
              </Show>
              <button
                type="button"
                class="sidebar-head-toggle sidebar-head-search"
                title="搜索会话"
                aria-label="搜索会话"
                onClick={() => { closeMobileNav(); setSearchOpen(true); }}
              >
                <IconSearch size={15} />
              </button>
              <button
                type="button"
                class="sidebar-head-toggle"
                title="关闭导航栏"
                aria-label="关闭导航栏"
                onClick={closeMobileNav}
              >
                <IconX size={16} />
              </button>
            </div>
            <nav class="mobile-mode-tabs" aria-label="主区域">
              <button
                type="button"
                class={["mobile-mode-tab", { active: !!state.currentId || state.view === "home" }]}
                onClick={() => { if (!state.currentId && state.view !== "home") setView("home"); closeMobileNav(); }}
              >
                <IconChat size={14} />
                <span>对话</span>
              </button>
              <button
                type="button"
                class={["mobile-mode-tab", { active: !state.currentId && state.view === "schedule" }]}
                onClick={() => switchView("schedule")}
              >
                <IconCalendar size={14} />
                <span>日程</span>
              </button>
              <Show when={state.settings?.knowledgeGraphEnabled}>
                <button
                  type="button"
                  class={["mobile-mode-tab", { active: !state.currentId && (state.view === "knowledge" || state.view === "jianpu") }]}
                  onClick={() => switchView("knowledge")}
                >
                  <IconClue size={14} />
                  <span>知识图谱</span>
                </button>
              </Show>
            </nav>
          </div>
        </Show>
        <Show when={!isMobileViewport() && titlebarTabs()} keyed>{(mount) => <Portal mount={mount}>
        <nav class="mode-seg secondary" aria-label="主区域">
          <button
            type="button"
            class={["mode-seg-btn", { active: !!state.currentId || state.view === "home" }]}
            aria-current={!!state.currentId || state.view === "home" ? "page" : undefined}
            onClick={() => { if (!state.currentId && state.view !== "home") setView("home"); }}
            title="对话工作区"
          >
            <span aria-hidden="true"><IconChat size={14} /></span>对话
          </button>
          <button
            type="button"
            class={["mode-seg-btn", { active: !state.currentId && state.view === "schedule" }]}
            aria-current={!state.currentId && state.view === "schedule" ? "page" : undefined}
            onClick={() => switchView("schedule")}
            title="定时任务日程表"
          >
            <span aria-hidden="true"><IconCalendar size={14} /></span>日程
          </button>
          <Show when={state.settings?.knowledgeGraphEnabled}>
            <button
              type="button"
              class={["mode-seg-btn", { active: !state.currentId && (state.view === "knowledge" || state.view === "jianpu") }]}
              aria-current={!state.currentId && (state.view === "knowledge" || state.view === "jianpu") ? "page" : undefined}
              onClick={() => switchView("knowledge")}
              title="查看操作路径与下一步分支"
            >
              <span aria-hidden="true"><IconClue size={15} /></span>知识图谱
            </button>
          </Show>
        </nav>
        </Portal>}</Show>
        <Show when={!isMobileViewport() && titlebarSide()} keyed>{(mount) => <Portal mount={mount}>
        <div class="brand">
          <IconNovaMark size={20} class="brand-icon" />
          <div class="brand-text">
            <span class="brand-name">Nova</span>
            <Show when={version()}>
              <button
                type="button"
                class="brand-version"
                ref={setVersionButton}
                title="点击静默检查更新"
                onClick={checkUpdateSilently}
              >
                v{version()}
              </button>
            </Show>
          </div>
          <span class="brand-spacer" />
          <Show when={state.relay.enabled}>
            <div class="relay-badge-wrap">
              <button type="button" aria-label="在线成员" class={`head-badge relay ${state.relay.connected ? "on" : "off"}`}>
                <IconBroadcast size={14} />
                <Show when={state.relay.connected && onlineCount() > 0}>
                  <span class="relay-count">{onlineCount()}</span>
                </Show>
              </button>
              <div class="relay-pop">
                <Show
                  when={state.relay.connected}
                  fallback={<div class="relay-pop-empty">团队中转站未连接</div>}
                >
                  <div class="relay-pop-head">
                    本群组在线 · {onlinePeers().length} 人
                  </div>
                  <Show
                    when={onlinePeers().length > 0}
                    fallback={<div class="relay-pop-empty">暂无在线成员</div>}
                  >
                    <For each={onlinePeers()}>
                      {(p) => {
                        const peerVersion = () => (p.token === myToken() ? version() || p.version : p.version)?.trim();
                        return (
                          <div class="relay-pop-peer" title={p.name}>
                            <span class="relay-pop-dot" />
                            <span class="relay-pop-name">{p.name}</span>
                            <Show when={p.token === myToken()}>
                              <span class="relay-pop-me">我</span>
                            </Show>
                            <span class="relay-pop-version" title={peerVersion() ? `v${peerVersion()}` : "该客户端尚未上报版本"}>
                              {peerVersion() ? `v${peerVersion()}` : "未上报"}
                            </span>
                          </div>
                        );
                      }}
                    </For>
                  </Show>
                </Show>
              </div>
            </div>
          </Show>
          <Show when={state.inbox.length > 0}>
            <button
              class="head-badge alert"
              title={`收到 ${state.inbox.length} 个 Flow`}
              onClick={props.onOpenInbox}
            >
              <IconBell size={14} />
              <span class="badge-count">{state.inbox.length}</span>
            </button>
          </Show>
          <Show when={state.update?.staged || state.updateStaging}>
            <button
              class={`head-badge update ${state.updateStaging ? "busy" : "ready"}`}
              title={state.updateStaging ? "正在下载新版本…" : "新版本已就绪，点击更新"}
              onClick={props.onOpenUpdate}
            >
              <Show when={state.updateStaging} fallback={<IconDownload size={14} />}>
                <span class="spinner small" />
              </Show>
            </button>
          </Show>
          <button
            type="button"
            class="sidebar-head-toggle sidebar-head-search"
            title="搜索会话"
            aria-label="搜索会话"
            onClick={() => setSearchOpen(true)}
          >
            <IconSearch size={14} />
          </button>
          <button
            type="button"
            class="sidebar-head-toggle"
            title={collapsed() ? "固定展开侧边栏" : "收起为图标栏"}
            aria-label={collapsed() ? "固定展开侧边栏" : "收起侧边栏"}
            aria-controls="main-sidebar"
            aria-expanded={sidebarOpen() ? "true" : "false"}
            onClick={() => {
              cancelHover();
              setCollapsed(!collapsed());
              setHovered(false);
              setKeyboardFocus(false);
            }}
          >
            <IconChevronLeft size={14} />
          </button>
        </div>
        </Portal>}</Show>
        <button class="new-thread-btn" onClick={openHome}>
          <IconPlus size={15} />
          新对话
        </button>
      </div>

      <Show when={searchOpen()}>
        <SessionSearchModal onOpen={openHistoryThread} onClose={() => setSearchOpen(false)} />
      </Show>
      <div class="thread-list">
        <Show
          when={currentGroups().length > 0}
          fallback={
            <div class="thread-empty">还没有会话。在右侧输入任务开始。</div>
          }
        >
          <Show when={showHistoryByTime()}>
            <For each={timeRows()}>
              {(row) => (
                <ThreadRow
                  thread={row.thread}
                  mergedChild={row.mergedChild}
                  historyProject={state.settings?.simpleMode ? undefined : groupName(row.cwd)}
                />
              )}
            </For>
          </Show>
          <Show when={!showHistoryByTime()}>
            <For each={currentGroups()}>
              {([cwd, threads]) => {
                const guestThread = threads.find((t) => t.roamingRole === "guest");
                const isRemote = !!guestThread;
                const peerName = guestThread?.roamingPeerName ?? "";
                const rows = () => threadTreeRows(threads);
                const projectCollapsed = () => sidebarLayout.collapsedProjects.includes(cwd);
                const expanded = () => expandedGroups().has(cwd);
                const collapsible = () => rows().length > COLLAPSED_THREAD_LIMIT;
                const visibleRows = () =>
                  collapsible() && !expanded()
                    ? rows().slice(0, COLLAPSED_THREAD_LIMIT)
                    : rows();
                return (
                  <div class="thread-group">
                    <div
                      class="group-label"
                      title={
                        isRemote
                          ? `${peerName} 的目录（漫游，只读）\n${cwd}`
                          : `${cwd}\n右键：新终端 / 打开终端 / 资源管理器`
                      }
                      onContextMenu={(e) => {
                        e.preventDefault();
                        setMenu({
                          x: Math.min(e.clientX, window.innerWidth - 180),
                          y: Math.min(e.clientY, Math.max(8, window.innerHeight - 130 - extraMenuHeight())),
                          path: cwd,
                          remote: isRemote,
                        });
                      }}
                    >
                      <button
                        type="button"
                        class="group-project-toggle"
                        aria-expanded={!projectCollapsed() ? "true" : "false"}
                        aria-label={`${projectCollapsed() ? "展开" : "收起"}项目 ${groupName(cwd)}`}
                        onClick={() => toggleProject(cwd)}
                      >
                        {isRemote ? <IconBroadcast size={12} /> : <IconFolder size={12} />}
                        <span class="group-name">{groupName(cwd)}</span>
                        <Show when={isRemote}>
                          <span class="group-roam" title={`在 ${peerName} 的机器上执行`}>
                            @{peerName}
                          </span>
                        </Show>
                        <IconChevron size={12} open={!projectCollapsed()} />
                      </button>
                      <button
                        class="group-delete"
                        title="删除该文件夹里的会话"
                        disabled={
                          deletingGroup() === cwd ||
                          threads.every((t) => state.running[t.id] || t.starred)
                        }
                        onClick={(e) => {
                          e.stopPropagation();
                          void removeGroup(cwd, threads);
                        }}
                      >
                        <IconTrash size={12} />
                      </button>
                    </div>
                    <Show when={!projectCollapsed()}>
                      <For each={visibleRows()}>
                        {(row) => (
                          <ThreadRow
                            thread={row.thread}
                            child={row.child}
                            childCount={row.childCount}
                            mergedChild={row.mergedChild}
                          />
                        )}
                      </For>
                      <Show when={collapsible()}>
                        <button
                          type="button"
                          class={["thread-group-toggle", { expanded: expanded() }]}
                          aria-expanded={expanded() ? "true" : "false"}
                          aria-label={
                            expanded()
                              ? "收起会话"
                              : `展开其余 ${rows().length - COLLAPSED_THREAD_LIMIT} 个会话`
                          }
                          title={
                            expanded()
                              ? `收起到最近 ${COLLAPSED_THREAD_LIMIT} 个会话`
                              : `展开其余 ${rows().length - COLLAPSED_THREAD_LIMIT} 个会话`
                          }
                          onClick={() => toggleGroup(cwd)}
                        >
                          <IconChevron size={14} open />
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

      <div class="sidebar-foot">
        <div class="sidebar-foot-actions">
          <button class="settings-btn" onClick={() => { closeMobileNav(); props.onOpenSettings(); }}>
            <IconGear size={15} />
            设置
          </button>
          <button class="settings-btn" onClick={() => { closeMobileNav(); props.onOpenAchievements(); }}>
            <IconTrophy size={15} />
            成就
            <Show when={state.unseenAchievementIds.length > 0}>
              <span class="sidebar-badge">{state.unseenAchievementIds.length}</span>
            </Show>
          </button>
          <button
            type="button"
            class="settings-btn sidebar-theme-btn"
            title={`当前：${currentThemeMeta().title} · 点击切到${upcomingThemeMeta().title}`}
            aria-label={`当前${currentThemeMeta().shortLabel}，切换到${upcomingThemeMeta().shortLabel}`}
            onClick={() => setTheme(upcomingThemeId())}
          >
            <Show
              when={isConanTheme(state.theme)}
              fallback={
                <Show
                  when={isNyankoTheme(state.theme)}
                  fallback={
                    <Show
                      when={isZhaolieTheme(state.theme)}
                      fallback={
                        <Show
                          when={isNanyuanTheme(state.theme)}
                          fallback={
                            <Show
                              when={isGujianTheme(state.theme)}
                              fallback={
                                <Show
                                  when={state.theme === "rainbow"}
                                  fallback={
                                    <Show when={state.theme === "ink-light"} fallback={<IconStarlight size={15} />}>
                                      <IconBlueprint size={15} />
                                    </Show>
                                  }
                                >
                                  <IconPrism size={15} />
                                </Show>
                              }
                            >
                              <IconOldSword size={15} />
                            </Show>
                          }
                        >
                          <IconNanyuanMoon size={15} />
                        </Show>
                      }
                    >
                      <IconTwinSwords size={15} />
                    </Show>
                  }
                >
                  <IconNyankoCat size={15} />
                </Show>
              }
            >
              <Show when={state.theme === "kid-dark"} fallback={<IconHaibaraSnow size={15} />}>
                <IconKidHat size={15} />
              </Show>
            </Show>
          </button>
        </div>
      </div>

      <Show when={tmenu()}>
        <div class="ctx-menu" style={{ left: `${tmenu()!.x}px`, top: `${tmenu()!.y}px` }}>
          <button
            class="ctx-item"
            onClick={() => openNewTerminal(tmenu()!.wt.path)}
          >
            <IconTerminal size={13} />
            新终端
          </button>
          <For each={customTerminalMenus()}>
            {(item) => (
              <button
                class="ctx-item"
                title={item.command.trim() || item.shell.trim() || (item.mode === "antigravity" ? "反重力 CLI" : item.mode === "devin" ? "Devin CLI" : "新建终端会话")}
                onClick={() => openNewTerminal(tmenu()!.wt.path, item)}
              >
                <Show
                  when={item.mode === "antigravity"}
                  fallback={
                    <Show when={item.mode === "devin"} fallback={<IconTerminal size={13} />}>
                      <IconDevinCli size={13} class="cli-icon devin-cli" />
                    </Show>
                  }
                >
                  <IconAntigravityCli size={13} class="cli-icon antigravity-cli" />
                </Show>
                {item.name.trim()}
              </button>
            )}
          </For>
          <Show
            when={!tmenu()!.running}
            fallback={<div class="ctx-note">会话正在运行，停止后才能合并</div>}
          >
            <button
              class="ctx-item"
              onClick={() => void openMergeModal(tmenu()!.id, tmenu()!.wt)}
            >
              <IconMerge size={13} />
              合并到分支…
            </button>
          </Show>
          <button
            class="ctx-item"
            onClick={() => {
              void api.openInTerminal(tmenu()!.wt.path);
              closeMenu();
            }}
          >
            <IconTerminal size={13} />
            在终端中打开 worktree
          </button>
          <button
            class="ctx-item"
            onClick={() => {
              void api.openInExplorer(tmenu()!.wt.path);
              closeMenu();
            }}
          >
            <IconFolder size={13} />
            在资源管理器中打开 worktree
          </button>
        </div>
      </Show>

      <Show when={mergeFor()}>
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
      </Show>

      <Show when={menu()}>
        <div class="ctx-menu" style={{ left: `${menu()!.x}px`, top: `${menu()!.y}px` }}>
          <Show
            when={!menu()!.remote}
            fallback={<div class="ctx-note">队友的目录，无法在本机操作</div>}
          >
            <button
              class="ctx-item"
              onClick={() => openNewTerminal(menu()!.path)}
            >
              <IconTerminal size={13} />
              新终端
            </button>
            <For each={customTerminalMenus()}>
              {(item) => (
                <button
                  class="ctx-item"
                  title={item.command.trim() || item.shell.trim() || (item.mode === "antigravity" ? "反重力 CLI" : item.mode === "devin" ? "Devin CLI" : "新建终端会话")}
                  onClick={() => openNewTerminal(menu()!.path, item)}
                >
                  <Show
                    when={item.mode === "antigravity"}
                    fallback={
                      <Show when={item.mode === "devin"} fallback={<IconTerminal size={13} />}>
                        <IconDevinCli size={13} class="cli-icon devin-cli" />
                      </Show>
                    }
                  >
                    <IconAntigravityCli size={13} class="cli-icon antigravity-cli" />
                  </Show>
                  {item.name.trim()}
                </button>
              )}
            </For>
            <button
              class="ctx-item"
              onClick={() => {
                void api.openInTerminal(menu()!.path);
                closeMenu();
              }}
            >
              <IconTerminal size={13} />
              在终端中打开
            </button>
            <button
              class="ctx-item"
              onClick={() => {
                void api.openInExplorer(menu()!.path);
                closeMenu();
              }}
            >
              <IconFolder size={13} />
              在资源管理器中打开
            </button>
          </Show>
        </div>
      </Show>
    </aside>
    </div>
  );
}
