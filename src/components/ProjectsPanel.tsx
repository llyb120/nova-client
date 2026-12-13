import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { createMemo, createSignal, For, onSettled, Show } from "solid-js";
import { api } from "../ipc";
import {
  activateTab,
  activeTabRootId,
  closeRailPanel,
  favoriteProjects,
  isFavoriteProject,
  normalizeProjectPath,
  openNewSessionForProject,
  openRailPanel,
  projectColor,
  projectKeyForThread,
  projectShortName,
  threadChainStatus,
  toggleFavoriteProject,
  visibleThreadsList,
} from "../sessionTabsStore";
import { createTerminalThread, showToast, state } from "../store";
import type { ThreadMeta, WorktreeRecord } from "../types";
import { isScratch } from "../utils";
import {
  IconChevron,
  IconFolder,
  IconGitBranch,
  IconLayers,
  IconPlus,
  IconSearch,
  IconStar,
  IconTerminal,
} from "./icons";

interface ProjectSummary {
  path: string;
  name: string;
  color: string;
  favorite: boolean;
  isCurrent: boolean;
  runningCount: number;
  unreadCount: number;
  waitingCount: number;
  sessionCount: number;
  latestThread: ThreadMeta | null;
  lastUpdatedAt: number;
  worktrees: Array<{ path: string; branch: string; threadId?: string }>;
}

/** 左侧「项目管理」临时面板：收藏项目、最近项目、当前分支、worktree 列表、各项目运行中与未读数量。 */
export function ProjectsPanel() {
  const [query, setQuery] = createSignal("");
  const [branchMap, setBranchMap] = createSignal<Record<string, string>>({});
  const [worktreeRecords, setWorktreeRecords] = createSignal<WorktreeRecord[]>([]);
  const [expandedWorktrees, setExpandedWorktrees] = createSignal<Record<string, boolean>>({});

  const visible = createMemo(() => visibleThreadsList(state.threads));

  const currentProjectPath = createMemo(() => {
    const activeRoot = activeTabRootId();
    if (activeRoot) {
      const t = visible().find((item) => item.id === activeRoot);
      if (t) return projectKeyForThread(visible(), t);
    }
    return state.cwd ? normalizeProjectPath(state.cwd) : "";
  });

  // 合并所有项目来源（收藏项目 + state.projects + 会话目录），聚合作业统计与 worktree。
  const allProjects = createMemo<ProjectSummary[]>(() => {
    const threads = visible();
    const validIds = new Set(threads.map((t) => t.id));
    const roots = threads.filter((t) => !t.parentThreadId || !validIds.has(t.parentThreadId));

    const map = new Map<
      string,
      {
        path: string;
        roots: ThreadMeta[];
        worktrees: Map<string, { path: string; branch: string; threadId?: string }>;
      }
    >();

    const ensure = (rawPath: string) => {
      const norm = normalizeProjectPath(rawPath);
      if (!norm || isScratch(norm) || norm === "__scratch__") return null;
      let entry = map.get(norm);
      if (!entry) {
        entry = { path: norm, roots: [], worktrees: new Map() };
        map.set(norm, entry);
      }
      return entry;
    };

    for (const fav of favoriteProjects()) ensure(fav);
    for (const p of state.projects) {
      if (p.worktree?.repo) {
        const entry = ensure(p.worktree.repo);
        if (entry) {
          const wtPath = normalizeProjectPath(p.path);
          entry.worktrees.set(wtPath, { path: wtPath, branch: p.worktree.branch });
        }
      } else {
        ensure(p.path);
      }
    }
    for (const wt of worktreeRecords()) {
      const entry = ensure(wt.repo);
      if (entry) {
        const wtPath = normalizeProjectPath(wt.path);
        entry.worktrees.set(wtPath, { path: wtPath, branch: wt.branch, threadId: wt.threadId || undefined });
      }
    }
    for (const root of roots) {
      const key = projectKeyForThread(threads, root);
      const entry = ensure(key);
      if (!entry) continue;
      entry.roots.push(root);
      if (root.worktree?.path) {
        const wtPath = normalizeProjectPath(root.worktree.path);
        entry.worktrees.set(wtPath, { path: wtPath, branch: root.worktree.branch, threadId: root.id });
      }
    }

    const curPath = currentProjectPath();
    const summaries: ProjectSummary[] = [];
    for (const entry of map.values()) {
      entry.roots.sort((a, b) => b.updatedAt - a.updatedAt);
      let runningCount = 0;
      let unreadCount = 0;
      let waitingCount = 0;
      for (const root of entry.roots) {
        const st = threadChainStatus(root.id);
        if (st.running) runningCount += 1;
        if (st.waiting) waitingCount += 1;
        unreadCount += st.unread;
      }
      summaries.push({
        path: entry.path,
        name: projectShortName(entry.path),
        color: projectColor(entry.path),
        favorite: isFavoriteProject(entry.path),
        isCurrent: entry.path === curPath,
        runningCount,
        unreadCount,
        waitingCount,
        sessionCount: entry.roots.length,
        latestThread: entry.roots[0] ?? null,
        lastUpdatedAt: entry.roots[0]?.updatedAt ?? 0,
        worktrees: [...entry.worktrees.values()],
      });
    }

    summaries.sort(
      (a, b) =>
        Number(b.isCurrent) - Number(a.isCurrent) ||
        Number(b.runningCount > 0) - Number(a.runningCount > 0) ||
        b.lastUpdatedAt - a.lastUpdatedAt ||
        a.name.localeCompare(b.name),
    );
    return summaries;
  });

  // 打开面板时拉取 worktree 记录与主要项目当前 Git 分支（轻量并发、失败忽略）。
  onSettled(() => {
    let alive = true;
    void api
      .listWorktrees()
      .then((records) => {
        if (alive) setWorktreeRecords(records);
      })
      .catch(() => {});

    const targets = allProjects().slice(0, 14);
    for (const proj of targets) {
      void api
        .listBranches(proj.path)
        .then((res) => {
          if (!alive || !res?.current) return;
          setBranchMap((prev) =>
            prev[proj.path] === res.current ? prev : { ...prev, [proj.path]: res.current },
          );
        })
        .catch(() => {});
    }
    return () => {
      alive = false;
    };
  });

  const filtered = createMemo(() => {
    const q = query().trim().toLowerCase();
    if (!q) return allProjects();
    return allProjects().filter(
      (p) =>
        p.name.toLowerCase().includes(q) ||
        p.path.toLowerCase().includes(q) ||
        (branchMap()[p.path] ?? "").toLowerCase().includes(q) ||
        p.worktrees.some((wt) => wt.branch.toLowerCase().includes(q)),
    );
  });

  const favorites = createMemo(() => filtered().filter((p) => p.favorite));
  const recents = createMemo(() => filtered().filter((p) => !p.favorite));

  const openProject = async (proj: ProjectSummary) => {
    if (proj.latestThread) {
      await activateTab(proj.latestThread.id, { closeOverlay: true });
    } else {
      openNewSessionForProject(proj.path);
    }
  };

  const browseFolder = async () => {
    const dir = await openDialog({ directory: true, title: "选择项目目录" });
    if (typeof dir === "string" && dir) {
      openNewSessionForProject(dir);
    }
  };

  const toggleWtExpand = (path: string) => {
    setExpandedWorktrees((prev) => ({ ...prev, [path]: !prev[path] }));
  };

  const renderProjectCard = (proj: ProjectSummary) => {
    const branch = () => branchMap()[proj.path] ?? "";
    const wtOpen = () => !!expandedWorktrees()[proj.path] || (proj.isCurrent && proj.worktrees.length > 0 && proj.worktrees.length <= 3);

    return (
      <div class={["project-panel-card", { current: proj.isCurrent }]}>
        <div
          data-folder-nav-item="true"
          class="project-panel-card-main"
          role="button"
          tabindex={0}
          title={proj.latestThread ? `打开最近会话：${proj.latestThread.title}` : `在 ${proj.name} 中新建会话`}
          onClick={() => void openProject(proj)}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              void openProject(proj);
            }
          }}
        >
          <div class="project-panel-card-top">
            <span class="project-panel-dot" style={{ background: proj.color }} />
            <span class="project-panel-name">{proj.name}</span>
            <Show when={proj.isCurrent}>
              <span class="project-panel-current-tag">当前</span>
            </Show>
            <div class="project-panel-counts">
              <Show when={proj.runningCount > 0}>
                <span class="project-panel-badge running" title={`${proj.runningCount} 个运行中任务`}>
                  {proj.runningCount} 运行
                </span>
              </Show>
              <Show when={proj.unreadCount > 0}>
                <span class="project-panel-badge unread" title={`${proj.unreadCount} 条未读结果`}>
                  {proj.unreadCount} 未读
                </span>
              </Show>
            </div>
            <button
              type="button"
              class={["project-panel-fav-btn", { active: proj.favorite }]}
              title={proj.favorite ? "取消收藏项目" : "收藏项目"}
              onClick={(e) => {
                e.stopPropagation();
                toggleFavoriteProject(proj.path);
              }}
            >
              <IconStar size={12} filled={proj.favorite} />
            </button>
          </div>

          <div class="project-panel-path" title={proj.path}>{proj.path}</div>

          <div class="project-panel-meta-row">
            <Show when={branch()}>
              <span class="project-panel-branch" title={`当前分支：${branch()}`}>
                <IconGitBranch size={11} />
                {branch()}
              </span>
            </Show>
            <span class="project-panel-stat">{proj.sessionCount} 个会话</span>
            <Show when={proj.worktrees.length > 0}>
              <button
                type="button"
                class="project-panel-wt-toggle"
                onClick={(e) => {
                  e.stopPropagation();
                  toggleWtExpand(proj.path);
                }}
              >
                <IconChevron size={11} open={wtOpen()} />
                {proj.worktrees.length} worktree
              </button>
            </Show>
          </div>
        </div>

        <div class="project-panel-actions">
          <button
            type="button"
            class="project-panel-act"
            title="在此项目新建对话"
            onClick={() => openNewSessionForProject(proj.path)}
          >
            <IconPlus size={12} />
            新会话
          </button>
          <button
            type="button"
            class="project-panel-act"
            title="在会话面板中查看此项目全部会话"
            onClick={() => openRailPanel("sessions", proj.path)}
          >
            <IconLayers size={12} />
            会话 ({proj.sessionCount})
          </button>
          <button
            type="button"
            class="project-panel-act icon-only"
            title="新建内置终端会话"
            onClick={() => {
              closeRailPanel();
              void createTerminalThread(proj.path).catch((e) => showToast(String(e)));
            }}
          >
            <IconTerminal size={12} />
          </button>
          <button
            type="button"
            class="project-panel-act icon-only"
            title="在资源管理器中打开"
            onClick={() => void api.openInExplorer(proj.path).catch((e) => showToast(String(e)))}
          >
            <IconFolder size={12} />
          </button>
        </div>

        <Show when={proj.worktrees.length > 0 && wtOpen()}>
          <div class="project-panel-wt-list">
            <For each={proj.worktrees}>
              {(wt) => (
                <div class="project-panel-wt-row">
                  <button
                    type="button"
                    data-folder-nav-item="true"
                    class="project-panel-wt-main"
                    title={wt.path}
                    onClick={() => {
                      if (wt.threadId && visible().some((t) => t.id === wt.threadId)) {
                        void activateTab(wt.threadId, { closeOverlay: true });
                      } else {
                        openNewSessionForProject(wt.path);
                      }
                    }}
                  >
                    <IconGitBranch size={11} />
                    <span class="project-panel-wt-branch">{wt.branch}</span>
                  </button>
                  <button
                    type="button"
                    class="project-panel-wt-btn"
                    title="在此 worktree 新建会话"
                    onClick={() => openNewSessionForProject(wt.path)}
                  >
                    <IconPlus size={11} />
                  </button>
                  <button
                    type="button"
                    class="project-panel-wt-btn"
                    title="外部终端打开 worktree"
                    onClick={() => void api.openInTerminal(wt.path).catch((e) => showToast(String(e)))}
                  >
                    <IconTerminal size={11} />
                  </button>
                </div>
              )}
            </For>
          </div>
        </Show>
      </div>
    );
  };

  return (
    <div class="rail-panel-body projects-panel">
      <div class="rail-panel-toolbar">
        <label class="rail-panel-search">
          <IconSearch size={13} />
          <input
            type="search"
            placeholder="搜索项目、路径或分支…"
            value={query()}
            onInput={(e) => setQuery(e.currentTarget.value)}
          />
        </label>
        <button
          type="button"
          class="rail-panel-tool-btn"
          title="选择本地文件夹新建会话"
          onClick={() => void browseFolder()}
        >
          <IconFolder size={13} />
        </button>
      </div>

      <div class="rail-panel-scroll">
        <Show when={favorites().length > 0}>
          <div class="rail-panel-section-title">收藏项目 ({favorites().length})</div>
          <div class="projects-panel-list">
            <For each={favorites()}>{(proj) => renderProjectCard(proj)}</For>
          </div>
        </Show>

        <div class="rail-panel-section-title">
          最近项目 ({recents().length})
        </div>
        <Show
          when={recents().length > 0 || favorites().length > 0}
          fallback={
            <div class="rail-panel-empty">
              暂无项目记录，点击右上角文件夹图标打开一个本地目录。
            </div>
          }
        >
          <div class="projects-panel-list">
            <For each={recents()}>{(proj) => renderProjectCard(proj)}</For>
          </div>
        </Show>
      </div>
    </div>
  );
}
