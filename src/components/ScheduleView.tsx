import { confirm, open as openDialog } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, For, onSettled, Show } from "solid-js";
import { isMobileViewport } from "../responsive";
import { openThread, setView, showToast, state } from "../store";
import {
  addLocalDays,
  addLocalMonths,
  assignOccurrenceLanes,
  colorCssVar,
  defaultTaskInput,
  dirBasename,
  formatDuration,
  formatFriendlyRunTime,
  formatMonthDayTime,
  formatPeriodHeading,
  formatRelativeCountdown,
  formatScheduleRuleSummary,
  formatShortTime,
  getDayBounds,
  getMonthGridBounds,
  getWeekBounds,
  isFrequentTask,
  isSameLocalDay,
  onScheduleChanged,
  onScheduleRunUpdated,
  RUN_STATUS_META,
  RUN_TRIGGER_LABEL,
  SCHEDULE_PRESETS,
  scheduleCreate,
  scheduleDelete,
  scheduleList,
  scheduleListRuns,
  scheduleOccurrences,
  scheduleRunNow,
  scheduleToggle,
  startOfLocalDay,
  WEEKDAY_FULL,
  WEEKDAY_SHORT,
  type ScheduleOccurrence,
  type SchedulePresetTemplate,
  type ScheduleRunRecord,
  type ScheduleRunStatus,
  type ScheduledTask,
  type ScheduleViewMode,
} from "../schedule";
import {
  IconCalendar,
  IconChevronLeft,
  IconChevronRight,
  IconFolder,
  IconPause,
  IconPencil,
  IconPlay,
  IconPlus,
  IconRefresh,
  IconRepeat,
  IconSearch,
  IconStopwatch,
  IconTrash,
  IconX,
} from "./icons";
import { ScheduleInspector } from "./ScheduleInspector";
import { ScheduleTaskModal } from "./ScheduleTaskModal";
import { TitleBarPortal } from "./TitleBar";
import "./ScheduleView.css";

const HOUR_HEIGHT = 56;
const HOURS = Array.from({ length: 24 }, (_, h) => h);
const VIEW_MODES: ReadonlyArray<{ id: ScheduleViewMode; label: string }> = [
  { id: "week", label: "周" },
  { id: "day", label: "日" },
  { id: "month", label: "月" },
  { id: "list", label: "列表" },
];

type ListSubTab = "tasks" | "runs";
type RunStatusFilter = "all" | "running" | "succeeded" | "failed" | "skipped";

const RUN_FILTERS: ReadonlyArray<{ id: RunStatusFilter; label: string }> = [
  { id: "all", label: "全部" },
  { id: "running", label: "运行中" },
  { id: "succeeded", label: "已完成" },
  { id: "failed", label: "失败" },
  { id: "skipped", label: "已跳过" },
];

interface EnrichedOccurrence extends ScheduleOccurrence {
  task: ScheduledTask;
}

interface OverflowPopoverState {
  title: string;
  items: EnrichedOccurrence[];
  x: number;
  y: number;
}

function localUtcOffsetLabel(): string {
  const offsetMin = -new Date().getTimezoneOffset();
  const sign = offsetMin >= 0 ? "+" : "-";
  const abs = Math.abs(offsetMin);
  const h = Math.floor(abs / 60);
  const m = abs % 60;
  return m === 0 ? `UTC${sign}${h}` : `UTC${sign}${h}:${String(m).padStart(2, "0")}`;
}

function snapClickToMs(dayStartMs: number, offsetY: number): number {
  const rawMinutes = Math.max(0, Math.min(23 * 60 + 30, (offsetY / HOUR_HEIGHT) * 60));
  const snapped = Math.round(rawMinutes / 30) * 30;
  const hour = Math.min(23, Math.floor(snapped / 60));
  const minute = snapped % 60;
  const d = new Date(dayStartMs);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate(), hour, minute, 0, 0).getTime();
}

export default function ScheduleView() {
  const [viewMode, setViewMode] = createSignal<ScheduleViewMode>("week");
  const [listSubTab, setListSubTab] = createSignal<ListSubTab>("tasks");
  const [runStatusFilter, setRunStatusFilter] = createSignal<RunStatusFilter>("all");
  const [anchorMs, setAnchorMs] = createSignal<number>(startOfLocalDay(Date.now()));
  const [nowMs, setNowMs] = createSignal<number>(Date.now());

  const [tasks, setTasks] = createSignal<ScheduledTask[]>([]);
  const [occurrences, setOccurrences] = createSignal<ScheduleOccurrence[]>([]);
  const [globalRuns, setGlobalRuns] = createSignal<ScheduleRunRecord[]>([]);
  const [selectedTaskRuns, setSelectedTaskRuns] = createSignal<ScheduleRunRecord[]>([]);

  const [loading, setLoading] = createSignal(true);
  const [runsLoading, setRunsLoading] = createSignal(false);
  const [loadError, setLoadError] = createSignal("");

  const [searchQuery, setSearchQuery] = createSignal("");
  const [dirFilter, setDirFilter] = createSignal("");
  const [showPaused, setShowPaused] = createSignal(true);

  const [selectedTaskId, setSelectedTaskId] = createSignal<string | null>(null);
  const [focusedOccurrenceAt, setFocusedOccurrenceAt] = createSignal<number | null>(null);
  const [runningNowIds, setRunningNowIds] = createSignal<Record<string, boolean>>({});
  const [overflowPopover, setOverflowPopover] = createSignal<OverflowPopoverState | null>(null);

  // Create / Edit modal state
  const [modalOpen, setModalOpen] = createSignal(false);
  const [editingTask, setEditingTask] = createSignal<ScheduledTask | null>(null);
  const [modalInitialDateMs, setModalInitialDateMs] = createSignal<number | null>(null);

  let gridScrollRef: HTMLDivElement | undefined;
  let occTicket = 0;
  let runsTicket = 0;
  let disposed = false;
  let refreshTimer: number | undefined;
  let pendingRefresh = { tasks: false, occurrences: false, globalRuns: false, selectedRuns: false };

  const visibleRange = createMemo<{ fromMs: number; toMs: number } | null>(() => {
    const mode = viewMode();
    if (mode === "list") return null;
    const anchor = anchorMs();
    if (mode === "day") {
      const b = getDayBounds(anchor);
      return { fromMs: b.fromMs, toMs: b.toMs };
    }
    if (mode === "month") {
      const b = getMonthGridBounds(anchor, 0);
      return { fromMs: b.fromMs, toMs: b.toMs };
    }
    const b = getWeekBounds(anchor);
    return { fromMs: b.fromMs, toMs: b.toMs };
  });

  const visibleRangeKey = createMemo(() => {
    const r = visibleRange();
    return r ? `${r.fromMs}:${r.toMs}` : "";
  });

  const refreshTasks = async () => {
    try {
      const list = await scheduleList();
      if (disposed) return;
      setTasks(list);
      setLoadError("");
      // 若当前选中的任务已被删除，自动关闭右侧面板
      const selId = selectedTaskId();
      if (selId && !list.some((t) => t.id === selId)) {
        setSelectedTaskId(null);
        setFocusedOccurrenceAt(null);
      }
    } catch (err) {
      if (!disposed) setLoadError(String(err));
    }
  };

  const refreshOccurrences = async (range = visibleRange()) => {
    if (!range) return;
    const ticket = ++occTicket;
    try {
      const list = await scheduleOccurrences(range.fromMs, range.toMs);
      if (!disposed && ticket === occTicket) setOccurrences(list);
    } catch (err) {
      if (!disposed && ticket === occTicket) setLoadError(String(err));
    }
  };

  const refreshGlobalRuns = async () => {
    try {
      const list = await scheduleListRuns(null, 120);
      if (!disposed) setGlobalRuns(list);
    } catch {
      // 非致命错误，保持已有记录
    }
  };

  const refreshSelectedRuns = async (taskId = selectedTaskId()) => {
    if (!taskId) {
      setSelectedTaskRuns([]);
      return;
    }
    const ticket = ++runsTicket;
    setRunsLoading(true);
    try {
      const list = await scheduleListRuns(taskId, 50);
      if (!disposed && ticket === runsTicket) setSelectedTaskRuns(list);
    } catch {
      if (!disposed && ticket === runsTicket) setSelectedTaskRuns([]);
    } finally {
      if (!disposed && ticket === runsTicket) setRunsLoading(false);
    }
  };

  const refreshAll = async (includeOccurrences = true) => {
    setLoading(true);
    try {
      const jobs: Promise<unknown>[] = [refreshTasks(), refreshGlobalRuns()];
      if (includeOccurrences && visibleRange()) jobs.push(refreshOccurrences());
      if (selectedTaskId()) jobs.push(refreshSelectedRuns());
      await Promise.all(jobs);
    } finally {
      if (!disposed) setLoading(false);
    }
  };

  /** 合并短时间内的多次变更刷新（例如操作回调与后端 schedule:changed 事件同时到达）。 */
  const scheduleCoalescedRefresh = (opts: {
    tasks?: boolean;
    occurrences?: boolean;
    globalRuns?: boolean;
    selectedRuns?: boolean;
  }) => {
    if (opts.tasks) pendingRefresh.tasks = true;
    if (opts.occurrences) pendingRefresh.occurrences = true;
    if (opts.globalRuns) pendingRefresh.globalRuns = true;
    if (opts.selectedRuns) pendingRefresh.selectedRuns = true;
    if (refreshTimer !== undefined) return;
    refreshTimer = window.setTimeout(() => {
      refreshTimer = undefined;
      const flags = pendingRefresh;
      pendingRefresh = { tasks: false, occurrences: false, globalRuns: false, selectedRuns: false };
      if (disposed) return;
      if (flags.tasks) void refreshTasks();
      if (flags.occurrences && visibleRange()) void refreshOccurrences();
      if (flags.globalRuns) void refreshGlobalRuns();
      if (flags.selectedRuns && selectedTaskId()) void refreshSelectedRuns();
    }, 24);
  };

  const scrollGridToCurrentHour = () => {
    if (!gridScrollRef) return;
    const targetHour = Math.max(0, new Date().getHours() - 1);
    gridScrollRef.scrollTop = targetHour * HOUR_HEIGHT;
    if (isMobileViewport()) {
      const today = gridScrollRef.querySelector<HTMLElement>(".sched-day-head.today");
      if (today) gridScrollRef.scrollLeft = today.offsetLeft - (gridScrollRef.clientWidth - today.offsetWidth) / 2;
    }
  };

  onSettled(() => {
    // 初始 occurrences 由下方 visibleRangeKey 的 createEffect 负责拉取，避免重复 IPC
    void refreshAll(false);
    const clockTimer = window.setInterval(() => setNowMs(Date.now()), 30_000);
    const unlistens: Array<() => void> = [];

    void onScheduleChanged(() => {
      scheduleCoalescedRefresh({
        tasks: true,
        occurrences: true,
        globalRuns: true,
        selectedRuns: true,
      });
    }).then((fn) => {
      if (disposed) fn();
      else unlistens.push(fn);
    });

    void onScheduleRunUpdated((run) => {
      // 实时就地更新运行记录与任务状态，避免等待整表重拉
      setGlobalRuns((prev) => {
        const idx = prev.findIndex((r) => r.id === run.id);
        if (idx >= 0) {
          const next = prev.slice();
          next[idx] = run;
          return next;
        }
        return [run, ...prev].slice(0, 120);
      });
      if (selectedTaskId() === run.taskId) {
        setSelectedTaskRuns((prev) => {
          const idx = prev.findIndex((r) => r.id === run.id);
          if (idx >= 0) {
            const next = prev.slice();
            next[idx] = run;
            return next;
          }
          return [run, ...prev].slice(0, 50);
        });
      }
      setTasks((prev) =>
        prev.map((t) =>
          t.id === run.taskId
            ? {
                ...t,
                lastRunAt: run.startedAt,
                lastRunStatus: run.status,
                lastThreadId: run.threadId ?? t.lastThreadId,
              }
            : t,
        ),
      );
      setOccurrences((prev) =>
        prev.map((occ) =>
          occ.taskId === run.taskId &&
          (occ.run?.id === run.id || Math.abs(occ.at - run.scheduledFor) < 60_000)
            ? { ...occ, run }
            : occ,
        ),
      );
    }).then((fn) => {
      if (disposed) fn();
      else unlistens.push(fn);
    });

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (overflowPopover()) {
          setOverflowPopover(null);
        } else if (!modalOpen() && selectedTaskId()) {
          setSelectedTaskId(null);
          setFocusedOccurrenceAt(null);
        }
      }
    };
    const onDocClick = (e: MouseEvent) => {
      if (!overflowPopover()) return;
      const target = e.target as Element | null;
      if (!target?.closest(".sched-overflow-pop, .sched-overflow-btn, .sched-month-more")) {
        setOverflowPopover(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    document.addEventListener("mousedown", onDocClick);

    return () => {
      disposed = true;
      window.clearInterval(clockTimer);
      if (refreshTimer !== undefined) window.clearTimeout(refreshTimer);
      window.removeEventListener("keydown", onKeyDown);
      document.removeEventListener("mousedown", onDocClick);
      for (const off of unlistens) off();
    };
  });

  // 视图范围（原始字符串键）变化时拉取新区间排期；列表视图跳过
  createEffect(visibleRangeKey, (key) => {
    setOverflowPopover(null);
    if (!key) return;
    const range = visibleRange();
    if (range) void refreshOccurrences(range);
  });

  // 选中任务变化时拉取该任务的执行历史
  createEffect(
    () => selectedTaskId() ?? "",
    (id) => {
      if (!id) {
        setSelectedTaskRuns([]);
        return;
      }
      void refreshSelectedRuns(id);
    },
  );

  // 切换到周/日视图且有任务时自动滚到 currentHour - 1（使用原始字符串键，避免任务刷新导致滚回）
  createEffect(
    () => `${viewMode()}:${!loading() && tasks().length > 0 ? 1 : 0}`,
    (key) => {
      if (key === "week:1" || key === "day:1") {
        requestAnimationFrame(() => scrollGridToCurrentHour());
      }
    },
  );

  // ======================== Derived Data ========================

  const taskById = createMemo(() => new Map(tasks().map((t) => [t.id, t])));

  const uniqueDirs = createMemo(() => {
    const seen = new Set<string>();
    for (const t of tasks()) {
      if (t.cwd) seen.add(t.cwd);
    }
    return [...seen].sort((a, b) => dirBasename(a).localeCompare(dirBasename(b), "zh-CN"));
  });

  const filteredTasks = createMemo(() => {
    const q = searchQuery().trim().toLowerCase();
    const dir = dirFilter();
    const includePaused = showPaused();
    return tasks().filter((t) => {
      if (!includePaused && !t.enabled) return false;
      if (dir && t.cwd !== dir) return false;
      if (q) {
        const hay = `${t.name}\n${t.cwd}\n${t.prompt}\n${formatScheduleRuleSummary(t.schedule)}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  });

  const filteredTaskIds = createMemo(() => new Set(filteredTasks().map((t) => t.id)));

  const pausedCount = createMemo(() => tasks().filter((t) => !t.enabled).length);
  const enabledTasks = createMemo(() => tasks().filter((t) => t.enabled));

  const nextUpcomingTask = createMemo(() => {
    let earliest: ScheduledTask | null = null;
    for (const t of enabledTasks()) {
      if (t.nextRunAt == null) continue;
      if (!earliest || t.nextRunAt < earliest.nextRunAt!) earliest = t;
    }
    return earliest;
  });

  const headerSummaryText = createMemo(() => {
    const count = enabledTasks().length;
    if (count === 0) return "暂无启用任务";
    const next = nextUpcomingTask();
    if (next?.nextRunAt != null) {
      return `启用 ${count} · 下次 ${formatFriendlyRunTime(next.nextRunAt, nowMs())}`;
    }
    return `启用 ${count}`;
  });

  const frequentTasks = createMemo(() =>
    filteredTasks().filter((t) => isFrequentTask(t.schedule)),
  );

  const enrichedOccurrences = createMemo<EnrichedOccurrence[]>(() => {
    const byId = taskById();
    const allowed = filteredTaskIds();
    const result: EnrichedOccurrence[] = [];
    for (const occ of occurrences()) {
      if (!allowed.has(occ.taskId)) continue;
      const task = byId.get(occ.taskId);
      if (!task) continue;
      result.push({ ...occ, task });
    }
    return result;
  });

  // 周/日网格事件（排除高频任务，高频任务在顶部高频轨展示）
  const regularGridOccurrences = createMemo(() =>
    enrichedOccurrences().filter((o) => !isFrequentTask(o.task.schedule)),
  );

  const weekBounds = createMemo(() => getWeekBounds(anchorMs()));
  const dayBounds = createMemo(() => getDayBounds(anchorMs()));
  const monthBounds = createMemo(() => getMonthGridBounds(anchorMs(), nowMs()));

  const regularByDay = createMemo(() => {
    const map = new Map<number, EnrichedOccurrence[]>();
    for (const occ of regularGridOccurrences()) {
      const day = startOfLocalDay(occ.at);
      const list = map.get(day);
      if (list) list.push(occ);
      else map.set(day, [occ]);
    }
    return map;
  });

  const monthOccByDay = createMemo(() => {
    const map = new Map<number, EnrichedOccurrence[]>();
    // 高频任务在月视图顶部高频轨展示，不塞入每日格内（避免受后端 500 条上限截断导致月中消失）
    for (const occ of regularGridOccurrences()) {
      const day = startOfLocalDay(occ.at);
      const list = map.get(day);
      if (list) list.push(occ);
      else map.set(day, [occ]);
    }
    for (const list of map.values()) {
      list.sort((a, b) => a.at - b.at);
    }
    return map;
  });

  const sortedListTasks = createMemo(() =>
    filteredTasks()
      .slice()
      .sort((a, b) => {
        if (a.enabled !== b.enabled) return a.enabled ? -1 : 1;
        const an = a.nextRunAt ?? Number.MAX_SAFE_INTEGER;
        const bn = b.nextRunAt ?? Number.MAX_SAFE_INTEGER;
        if (an !== bn) return an - bn;
        return b.updatedAt - a.updatedAt;
      }),
  );

  const filteredGlobalRuns = createMemo(() => {
    const status = runStatusFilter();
    const q = searchQuery().trim().toLowerCase();
    const dir = dirFilter();
    const byId = taskById();
    return globalRuns().filter((run) => {
      if (status === "running" && run.status !== "running" && run.status !== "launching") {
        return false;
      }
      if (status !== "all" && status !== "running" && run.status !== status) {
        return false;
      }
      const task = byId.get(run.taskId);
      if (dir && task?.cwd !== dir) return false;
      if (q) {
        const hay = `${run.taskName}\n${task?.cwd ?? ""}\n${run.error ?? ""}\n${run.skipReason ?? ""}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  });

  const selectedTask = createMemo(() => {
    const id = selectedTaskId();
    return id ? (taskById().get(id) ?? null) : null;
  });

  const currentTimeMinutes = createMemo(() => {
    const d = new Date(nowMs());
    return d.getHours() * 60 + d.getMinutes();
  });

  // ======================== Actions ========================

  const stepPeriod = (delta: -1 | 1) => {
    const mode = viewMode();
    if (mode === "day") setAnchorMs((ms) => addLocalDays(ms, delta));
    else if (mode === "month") setAnchorMs((ms) => addLocalMonths(ms, delta));
    else setAnchorMs((ms) => addLocalDays(ms, delta * 7));
  };

  const goToday = () => {
    setAnchorMs(startOfLocalDay(Date.now()));
    if (viewMode() === "week" || viewMode() === "day") {
      requestAnimationFrame(() => scrollGridToCurrentHour());
    }
  };

  const openCreateModal = (initialMs?: number | null) => {
    setEditingTask(null);
    setModalInitialDateMs(initialMs ?? null);
    setModalOpen(true);
    setOverflowPopover(null);
  };

  const openEditModal = (task: ScheduledTask) => {
    setEditingTask(task);
    setModalInitialDateMs(null);
    setModalOpen(true);
    setOverflowPopover(null);
  };

  const selectTask = (taskId: string, occAt?: number | null) => {
    setSelectedTaskId(taskId);
    setFocusedOccurrenceAt(occAt ?? null);
    setOverflowPopover(null);
  };

  const handleToggle = async (task: ScheduledTask, enabled: boolean) => {
    // 乐观更新，失败回退
    setTasks((prev) => prev.map((t) => (t.id === task.id ? { ...t, enabled } : t)));
    try {
      const updated = await scheduleToggle(task.id, enabled);
      setTasks((prev) => prev.map((t) => (t.id === updated.id ? updated : t)));
      showToast(enabled ? `已启用「${updated.name}」` : `已暂停「${updated.name}」`);
      scheduleCoalescedRefresh({ occurrences: true });
    } catch (err) {
      setTasks((prev) => prev.map((t) => (t.id === task.id ? task : t)));
      showToast(`切换状态失败：${String(err)}`);
    }
  };

  const handleRunNow = async (task: ScheduledTask) => {
    if (runningNowIds()[task.id]) return;
    setRunningNowIds((prev) => ({ ...prev, [task.id]: true }));
    try {
      const run = await scheduleRunNow(task.id);
      if (run.status === "failed") {
        showToast(`启动「${task.name}」失败：${run.error || "未知错误"}`);
      } else if (run.status === "skipped") {
        showToast(`已跳过「${task.name}」：${run.skipReason || "上一次仍在运行"}`);
      } else {
        showToast(`已启动「${task.name}」，会话正在后台执行`);
      }
      const alreadySelected = selectedTaskId() === task.id;
      setSelectedTaskId(task.id);
      scheduleCoalescedRefresh({
        occurrences: true,
        globalRuns: true,
        selectedRuns: alreadySelected,
      });
    } catch (err) {
      showToast(`立即运行失败：${String(err)}`);
    } finally {
      setRunningNowIds((prev) => {
        const next = { ...prev };
        delete next[task.id];
        return next;
      });
    }
  };

  const handleDelete = async (task: ScheduledTask) => {
    const ok = await confirm(`删除定时任务「${task.name}」？\n\n已启动的历史会话会保留，不会删除聊天记录。`, {
      title: "删除定时任务",
      kind: "warning",
    });
    if (!ok) return;
    try {
      await scheduleDelete(task.id);
      if (selectedTaskId() === task.id) {
        setSelectedTaskId(null);
        setFocusedOccurrenceAt(null);
      }
      showToast(`已删除「${task.name}」`);
      scheduleCoalescedRefresh({ tasks: true, occurrences: true, globalRuns: true });
    } catch (err) {
      showToast(`删除失败：${String(err)}`);
    }
  };

  const handleOpenThread = (threadId: string) => {
    setView("home");
    void openThread(threadId);
  };

  const handleApplyPreset = async (preset: SchedulePresetTemplate) => {
    const fallbackDir = state.projects.find((p) => p.path && !p.worktree)?.path;
    const picked = await openDialog({
      directory: true,
      defaultPath: fallbackDir,
      title: `为「${preset.name}」选择目标工作目录`,
    });
    if (typeof picked !== "string" || !picked) return;
    try {
      const input = defaultTaskInput({
        name: preset.name,
        prompt: preset.prompt,
        schedule: preset.schedule,
        color: preset.color,
        cwd: picked,
      });
      const created = await scheduleCreate(input);
      showToast(`已创建定时任务「${created.name}」`);
      setSelectedTaskId(created.id);
      scheduleCoalescedRefresh({ tasks: true, occurrences: true, globalRuns: true });
    } catch (err) {
      showToast(`创建失败：${String(err)}`);
    }
  };

  const openOverflow = (title: string, items: EnrichedOccurrence[], e: MouseEvent) => {
    e.stopPropagation();
    const popW = 280;
    const popH = Math.min(320, 48 + items.length * 46);
    const x = Math.max(12, Math.min(e.clientX, window.innerWidth - popW - 12));
    const y = Math.max(54, Math.min(e.clientY + 6, window.innerHeight - popH - 12));
    setOverflowPopover({ title, items, x, y });
  };

  const handleModalSaved = (saved: ScheduledTask, runAfterSave?: boolean) => {
    const alreadySelected = selectedTaskId() === saved.id;
    setModalOpen(false);
    setEditingTask(null);
    setModalInitialDateMs(null);
    setSelectedTaskId(saved.id);
    setFocusedOccurrenceAt(null);
    scheduleCoalescedRefresh({
      tasks: true,
      occurrences: true,
      globalRuns: true,
      selectedRuns: alreadySelected || !!runAfterSave,
    });
  };

  const handleModalDeleted = (taskId: string) => {
    setModalOpen(false);
    setEditingTask(null);
    if (selectedTaskId() === taskId) {
      setSelectedTaskId(null);
      setFocusedOccurrenceAt(null);
    }
    scheduleCoalescedRefresh({ tasks: true, occurrences: true, globalRuns: true });
  };

  const statusToneOf = (occ: EnrichedOccurrence): "running" | "ok" | "error" | "warn" | "none" => {
    if (occ.run) return RUN_STATUS_META[occ.run.status].tone;
    if (!occ.task.dirValid) return "error";
    return "none";
  };

  // ======================== Sub-renderers ========================

  const renderFrequentStrip = () => (
    <Show when={frequentTasks().length > 0}>
      <div class="sched-freq-strip" aria-label="高频定时任务">
        <span class="sched-freq-label">高频</span>
        <div class="sched-freq-pills">
          <For each={frequentTasks()}>
            {(task) => {
              const isRunning = () =>
                task.lastRunStatus === "running" || task.lastRunStatus === "launching";
              return (
                <button
                  type="button"
                  class={[
                    "sched-freq-pill",
                    {
                      paused: !task.enabled,
                      selected: selectedTaskId() === task.id,
                      invalid: !task.dirValid,
                    },
                  ]}
                  style={{ "--task-color": colorCssVar(task.color) }}
                  onClick={() => selectTask(task.id, task.nextRunAt)}
                  title={`${task.name} · ${formatScheduleRuleSummary(task.schedule)}\n目录：${task.cwd}`}
                >
                  <span class="sched-color-dot" aria-hidden="true" />
                  <Show when={isRunning()}>
                    <span class="spinner small" />
                  </Show>
                  <span class="sched-freq-name">{task.name}</span>
                  <span class="sched-freq-rule">{formatScheduleRuleSummary(task.schedule)}</span>
                  <Show when={task.enabled && task.nextRunAt}>
                    {(nextAt) => (
                      <span class="sched-freq-next">下次 {formatShortTime(nextAt())}</span>
                    )}
                  </Show>
                  <Show when={!task.enabled}>
                    <span class="sched-freq-paused">已暂停</span>
                  </Show>
                </button>
              );
            }}
          </For>
        </div>
      </div>
    </Show>
  );

  const renderWeekView = () => {
    const days = () => weekBounds().days;
    const todayStart = () => startOfLocalDay(nowMs());
    const nowTopPx = () => (currentTimeMinutes() / 60) * HOUR_HEIGHT;
    const weekMaxLanes = () => (selectedTask() ? 2 : 3);

    return (
      <div class="sched-calendar-wrap">
        {renderFrequentStrip()}

        <div ref={gridScrollRef} class="sched-grid-scroll">
          <div class="sched-week-header">
            <div class="sched-gutter-corner" title="本地时区">
              {localUtcOffsetLabel()}
            </div>
            <For each={days()}>
              {(dayStart, idx) => {
                const d = new Date(dayStart);
                const isToday = () => dayStart === todayStart();
                return (
                  <button
                    type="button"
                    class={["sched-day-head", { today: isToday() }]}
                    onClick={() => {
                      setAnchorMs(dayStart);
                      setViewMode("day");
                    }}
                    title="点击切换到该日视图"
                  >
                    <span class="sched-day-dow">{WEEKDAY_FULL[idx()]}</span>
                    <span class="sched-day-num">{d.getDate()}</span>
                  </button>
                );
              }}
            </For>
          </div>

          <div class="sched-week-grid" style={{ height: `${24 * HOUR_HEIGHT}px` }}>
            <div class="sched-time-gutter" aria-hidden="true">
              <For each={HOURS}>
                {(h) => (
                  <div class="sched-hour-label" style={{ height: `${HOUR_HEIGHT}px` }}>
                    <Show when={h > 0}>
                      <span>{`${String(h).padStart(2, "0")}:00`}</span>
                    </Show>
                  </div>
                )}
              </For>
            </div>

            <For each={days()}>
              {(dayStart) => {
                const isToday = () => dayStart === todayStart();
                const layout = createMemo(() =>
                  assignOccurrenceLanes(
                    regularByDay().get(dayStart) ?? [],
                    dayStart,
                    45,
                    weekMaxLanes(),
                  ),
                );
                return (
                  <div
                    class={["sched-day-col", { today: isToday() }]}
                    onClick={(e) => {
                      if ((e.target as Element).closest(".sched-event-card, .sched-overflow-btn")) {
                        return;
                      }
                      const rect = e.currentTarget.getBoundingClientRect();
                      openCreateModal(snapClickToMs(dayStart, e.clientY - rect.top));
                    }}
                  >
                    <For each={HOURS}>
                      {(h) => (
                        <div
                          class="sched-hour-slot"
                          style={{ height: `${HOUR_HEIGHT}px` }}
                          data-hour={h}
                        />
                      )}
                    </For>

                    <Show when={isToday()}>
                      <div
                        class="sched-now-line"
                        style={{ top: `${nowTopPx()}px` }}
                        aria-hidden="true"
                      >
                        <span class="sched-now-dot" />
                      </div>
                    </Show>

                    <For each={layout().visible}>
                      {(placed) => {
                        const occ = placed.item;
                        const tone = () => statusToneOf(occ);
                        const isSelected = () =>
                          selectedTaskId() === occ.taskId &&
                          (focusedOccurrenceAt() == null || focusedOccurrenceAt() === occ.at);
                        const isMultiLane = placed.laneCount >= 2;
                        const topPx = Math.min(
                          24 * HOUR_HEIGHT - 44,
                          (placed.startMinutes / 60) * HOUR_HEIGHT,
                        );
                        const leftPct = (placed.lane / placed.laneCount) * 100;
                        const widthPct = 100 / placed.laneCount;
                        const padX = isMultiLane ? 2 : 3;
                        return (
                          <div
                            role="button"
                            tabindex="0"
                            class={[
                              "sched-event-card",
                              {
                                paused: !occ.task.enabled,
                                selected: isSelected(),
                                compact: isMultiLane,
                                [`tone-${tone()}`]: tone() !== "none",
                              },
                            ]}
                            style={{
                              "--task-color": colorCssVar(occ.task.color),
                              top: `${topPx}px`,
                              left: `calc(${leftPct}% + ${padX}px)`,
                              width: `calc(${widthPct}% - ${padX * 2}px)`,
                            }}
                            title={`${formatShortTime(occ.at)} · ${occ.task.name}\n目录：${occ.task.cwd}\n规则：${formatScheduleRuleSummary(occ.task.schedule)}`}
                            onClick={(e) => {
                              e.stopPropagation();
                              selectTask(occ.taskId, occ.at);
                            }}
                            onKeyDown={(e) => {
                              if (e.key === "Enter" || e.key === " ") {
                                e.preventDefault();
                                selectTask(occ.taskId, occ.at);
                              }
                            }}
                          >
                            <div class="sched-event-top">
                              <span class="sched-event-time">{formatShortTime(occ.at)}</span>
                              <Show when={!isMultiLane && occ.task.schedule.kind !== "once"}>
                                <span class="sched-event-repeat" aria-hidden="true">
                                  <IconRepeat size={10} />
                                </span>
                              </Show>
                              <Show when={tone() === "running"}>
                                <span class="spinner small sched-event-spin" title="运行中" />
                              </Show>
                              <Show when={tone() !== "none" && tone() !== "running"}>
                                <span
                                  class={["sched-event-dot", `tone-${tone()}`]}
                                  title={
                                    occ.run
                                      ? RUN_STATUS_META[occ.run.status].label
                                      : "目标目录不存在"
                                  }
                                />
                              </Show>
                            </div>
                            <div class="sched-event-name">{occ.task.name}</div>
                            <Show when={!isMultiLane}>
                              <div class="sched-event-dir">
                                <IconFolder size={10} />
                                <span>{dirBasename(occ.task.cwd)}</span>
                              </div>
                            </Show>

                            {/* 多泳道窄卡片隐藏悬浮快捷条，避免遮挡点击区域与截断按钮 */}
                            <Show when={!isMultiLane}>
                              <div class="sched-card-quick">
                                <button
                                  type="button"
                                  title="立即运行"
                                  aria-label={`立即运行 ${occ.task.name}`}
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    void handleRunNow(occ.task);
                                  }}
                                >
                                  <IconPlay size={11} />
                                </button>
                                <button
                                  type="button"
                                  title={occ.task.enabled ? "暂停" : "启用"}
                                  aria-label={occ.task.enabled ? "暂停任务" : "启用任务"}
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    void handleToggle(occ.task, !occ.task.enabled);
                                  }}
                                >
                                  <Show when={occ.task.enabled} fallback={<IconPlay size={11} />}>
                                    <IconPause size={11} />
                                  </Show>
                                </button>
                                <button
                                  type="button"
                                  title="编辑"
                                  aria-label={`编辑 ${occ.task.name}`}
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    openEditModal(occ.task);
                                  }}
                                >
                                  <IconPencil size={11} />
                                </button>
                              </div>
                            </Show>
                          </div>
                        );
                      }}
                    </For>

                    <For each={layout().overflows}>
                      {(cluster) => (
                        <button
                          type="button"
                          class="sched-overflow-btn"
                          style={{
                            top: `${Math.min(24 * HOUR_HEIGHT - 22, (cluster.startMinutes / 60) * HOUR_HEIGHT + 46)}px`,
                          }}
                          onClick={(e) =>
                            openOverflow(
                              `${formatShortTime(cluster.hidden[0].at)} 同时间段还有 ${cluster.hidden.length} 项`,
                              cluster.hidden,
                              e,
                            )
                          }
                        >
                          +{cluster.hidden.length}
                        </button>
                      )}
                    </For>
                  </div>
                );
              }}
            </For>
          </div>
        </div>
      </div>
    );
  };

  const renderDayView = () => {
    const dayStart = () => dayBounds().dayStart;
    const isToday = () => isSameLocalDay(dayStart(), nowMs());
    const nowTopPx = () => (currentTimeMinutes() / 60) * HOUR_HEIGHT;
    // 日视图展开卡片约 106px 高（~114 分钟），用 125 分钟窗口避免相邻小时卡片纵向重叠
    const layout = createMemo(() =>
      assignOccurrenceLanes(regularByDay().get(dayStart()) ?? [], dayStart(), 125, 3),
    );

    return (
      <div class="sched-calendar-wrap sched-day-view">
        {renderFrequentStrip()}

        <div ref={gridScrollRef} class="sched-grid-scroll">
          <div class="sched-day-grid" style={{ height: `${24 * HOUR_HEIGHT}px` }}>
            <div class="sched-time-gutter" aria-hidden="true">
              <For each={HOURS}>
                {(h) => (
                  <div class="sched-hour-label" style={{ height: `${HOUR_HEIGHT}px` }}>
                    <Show when={h > 0}>
                      <span>{`${String(h).padStart(2, "0")}:00`}</span>
                    </Show>
                  </div>
                )}
              </For>
            </div>

            <div
              class={["sched-day-col single", { today: isToday() }]}
              onClick={(e) => {
                if ((e.target as Element).closest(".sched-event-card, .sched-overflow-btn")) return;
                const rect = e.currentTarget.getBoundingClientRect();
                openCreateModal(snapClickToMs(dayStart(), e.clientY - rect.top));
              }}
            >
              <For each={HOURS}>
                {(h) => (
                  <div
                    class="sched-hour-slot"
                    style={{ height: `${HOUR_HEIGHT}px` }}
                    data-hour={h}
                  />
                )}
              </For>

              <Show when={isToday()}>
                <div class="sched-now-line" style={{ top: `${nowTopPx()}px` }} aria-hidden="true">
                  <span class="sched-now-dot" />
                </div>
              </Show>

              <For each={layout().visible}>
                {(placed) => {
                  const occ = placed.item;
                  const tone = () => statusToneOf(occ);
                  const isSelected = () =>
                    selectedTaskId() === occ.taskId &&
                    (focusedOccurrenceAt() == null || focusedOccurrenceAt() === occ.at);
                  const topPx = Math.min(
                    24 * HOUR_HEIGHT - 110,
                    (placed.startMinutes / 60) * HOUR_HEIGHT,
                  );
                  const leftPct = (placed.lane / placed.laneCount) * 100;
                  const widthPct = 100 / placed.laneCount;
                  const sessionBadge = () =>
                    `${occ.task.session.agentKind === "antigravity" ? "Antigravity" : "Lyra"} · ${occ.task.session.model?.trim() || "默认模型"}`;
                  return (
                    <div
                      role="button"
                      tabindex="0"
                      class={[
                        "sched-event-card expanded",
                        {
                          paused: !occ.task.enabled,
                          selected: isSelected(),
                          [`tone-${tone()}`]: tone() !== "none",
                        },
                      ]}
                      style={{
                        "--task-color": colorCssVar(occ.task.color),
                        top: `${topPx}px`,
                        left: `calc(${leftPct}% + 6px)`,
                        width: `calc(${widthPct}% - 12px)`,
                      }}
                      onClick={(e) => {
                        e.stopPropagation();
                        selectTask(occ.taskId, occ.at);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          selectTask(occ.taskId, occ.at);
                        }
                      }}
                    >
                      <div class="sched-day-card-head">
                        <span class="sched-event-time">{formatShortTime(occ.at)}</span>
                        <span class="sched-event-name">{occ.task.name}</span>
                        <Show when={occ.task.schedule.kind !== "once"}>
                          <span class="sched-day-rule-tag">
                            <IconRepeat size={10} />
                            {formatScheduleRuleSummary(occ.task.schedule)}
                          </span>
                        </Show>
                        <Show when={occ.run}>
                          {(run) => (
                            <span
                              class={[
                                "sched-status-badge",
                                `tone-${RUN_STATUS_META[run().status].tone}`,
                              ]}
                            >
                              {RUN_STATUS_META[run().status].label}
                            </span>
                          )}
                        </Show>
                        <span class="sched-day-model-tag">{sessionBadge()}</span>
                      </div>

                      <div class="sched-day-card-prompt">{occ.task.prompt}</div>

                      <div class="sched-day-card-foot">
                        <span
                          class={["sched-day-card-cwd", { invalid: !occ.task.dirValid }]}
                          title={occ.task.cwd}
                        >
                          <IconFolder size={12} />
                          <span>{occ.task.cwd}</span>
                        </span>
                        <div class="sched-day-card-actions">
                          <Show when={occ.run?.threadId}>
                            {(tid) => (
                              <button
                                type="button"
                                class="sched-inline-btn accent"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  handleOpenThread(tid());
                                }}
                              >
                                打开会话
                              </button>
                            )}
                          </Show>
                          <button
                            type="button"
                            class="sched-inline-btn"
                            disabled={!!runningNowIds()[occ.taskId]}
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleRunNow(occ.task);
                            }}
                          >
                            <IconPlay size={11} />
                            立即运行
                          </button>
                          <button
                            type="button"
                            class="sched-inline-btn"
                            onClick={(e) => {
                              e.stopPropagation();
                              openEditModal(occ.task);
                            }}
                          >
                            编辑
                          </button>
                        </div>
                      </div>
                    </div>
                  );
                }}
              </For>

              <For each={layout().overflows}>
                {(cluster) => (
                  <button
                    type="button"
                    class="sched-overflow-btn"
                    style={{
                      top: `${Math.min(24 * HOUR_HEIGHT - 22, (cluster.startMinutes / 60) * HOUR_HEIGHT + 108)}px`,
                    }}
                    onClick={(e) =>
                      openOverflow(
                        `${formatShortTime(cluster.hidden[0].at)} 同时间段还有 ${cluster.hidden.length} 项`,
                        cluster.hidden,
                        e,
                      )
                    }
                  >
                    +{cluster.hidden.length} 项
                  </button>
                )}
              </For>
            </div>
          </div>
        </div>
      </div>
    );
  };

  const renderMonthView = () => {
    const grid = () => monthBounds();
    return (
      <div class="sched-month-wrap">
        {renderFrequentStrip()}
        <div class="sched-month-weekdays">
          <For each={WEEKDAY_SHORT}>{(d) => <div class="sched-month-dow">周{d}</div>}</For>
        </div>
        <div class="sched-month-grid">
          <For each={grid().cells}>
            {(cell) => {
              const items = () => monthOccByDay().get(cell.dayStart) ?? [];
              const shown = () => items().slice(0, 3);
              const overflow = () => items().slice(3);
              const createMs = () => {
                const d = new Date(cell.dayStart);
                return new Date(d.getFullYear(), d.getMonth(), d.getDate(), 9, 0, 0, 0).getTime();
              };
              return (
                <div
                  class={[
                    "sched-month-cell",
                    { "out-month": !cell.inMonth, today: cell.isToday },
                  ]}
                >
                  <div class="sched-month-cell-head">
                    <button
                      type="button"
                      class="sched-month-day-btn"
                      onClick={() => {
                        setAnchorMs(cell.dayStart);
                        setViewMode("day");
                      }}
                      title="查看当日时间表"
                    >
                      {cell.dateNum}
                    </button>
                    <button
                      type="button"
                      class="sched-month-add-btn"
                      title="在此日期新建定时任务"
                      aria-label={`在 ${cell.dateNum} 日新建定时任务`}
                      onClick={() => openCreateModal(createMs())}
                    >
                      <IconPlus size={12} />
                    </button>
                  </div>

                  <div class="sched-month-items">
                    <For each={shown()}>
                      {(occ) => {
                        const tone = () => statusToneOf(occ);
                        return (
                          <button
                            type="button"
                            class={[
                              "sched-month-pill",
                              {
                                paused: !occ.task.enabled,
                                selected: selectedTaskId() === occ.taskId,
                              },
                            ]}
                            style={{ "--task-color": colorCssVar(occ.task.color) }}
                            onClick={() => selectTask(occ.taskId, occ.at)}
                            title={`${formatShortTime(occ.at)} · ${occ.task.name}`}
                          >
                            <span class="sched-color-dot sm" aria-hidden="true" />
                            <span class="sched-month-pill-time">{formatShortTime(occ.at)}</span>
                            <span class="sched-month-pill-name">{occ.task.name}</span>
                            <Show when={tone() !== "none"}>
                              <span class={["sched-event-dot", `tone-${tone()}`]} />
                            </Show>
                          </button>
                        );
                      }}
                    </For>
                    <Show when={overflow().length > 0}>
                      <button
                        type="button"
                        class="sched-month-more"
                        onClick={(e) => {
                          const d = new Date(cell.dayStart);
                          openOverflow(`${d.getMonth() + 1}月${d.getDate()}日 全部排期`, items(), e);
                        }}
                      >
                        +{overflow().length} 项
                      </button>
                    </Show>
                  </div>
                </div>
              );
            }}
          </For>
        </div>
      </div>
    );
  };

  const renderListView = () => (
    <div class="sched-list-wrap">
      <div class="sched-list-head">
        <div class="sched-subtabs" role="tablist" aria-label="列表视图分类">
          <button
            type="button"
            role="tab"
            aria-selected={listSubTab() === "tasks" ? "true" : "false"}
            class={["sched-subtab", { active: listSubTab() === "tasks" }]}
            onClick={() => setListSubTab("tasks")}
          >
            全部任务
            <em>{sortedListTasks().length}</em>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={listSubTab() === "runs" ? "true" : "false"}
            class={["sched-subtab", { active: listSubTab() === "runs" }]}
            onClick={() => setListSubTab("runs")}
          >
            执行记录
            <em>{filteredGlobalRuns().length}</em>
          </button>
        </div>

        <Show when={listSubTab() === "runs"}>
          <div class="sched-run-filters" role="group" aria-label="按执行状态筛选">
            <For each={RUN_FILTERS}>
              {(f) => (
                <button
                  type="button"
                  class={["sched-filter-chip", { active: runStatusFilter() === f.id }]}
                  onClick={() => setRunStatusFilter(f.id)}
                >
                  {f.label}
                </button>
              )}
            </For>
          </div>
        </Show>
      </div>

      <Show
        when={listSubTab() === "tasks"}
        fallback={
          <div class="sched-runs-log-list">
            <Show
              when={filteredGlobalRuns().length > 0}
              fallback={
                <div class="sched-list-empty">
                  <span>暂无符合条件的执行记录</span>
                </div>
              }
            >
              <For each={filteredGlobalRuns()}>
                {(run) => {
                  const meta = () => RUN_STATUS_META[run.status];
                  const linkedTask = () => taskById().get(run.taskId);
                  return (
                    <div
                      class={[
                        "sched-log-row",
                        { selected: selectedTaskId() === run.taskId },
                      ]}
                      style={{
                        "--task-color": colorCssVar(linkedTask()?.color ?? "accent"),
                      }}
                    >
                      <span class="sched-color-dot" aria-hidden="true" />
                      <span class="sched-log-time">{formatMonthDayTime(run.startedAt)}</span>
                      <button
                        type="button"
                        class="sched-log-task-name"
                        onClick={() => linkedTask() && selectTask(run.taskId, run.scheduledFor)}
                        title={run.taskName}
                      >
                        {run.taskName}
                      </button>
                      <span class="sched-run-trigger">{RUN_TRIGGER_LABEL[run.trigger]}</span>
                      <span class={["sched-status-badge", `tone-${meta().tone}`]}>
                        <Show when={meta().tone === "running"}>
                          <span class="spinner small" />
                        </Show>
                        {meta().label}
                      </span>
                      <span class="sched-run-dur">
                        {formatDuration(run.startedAt, run.finishedAt, nowMs())}
                      </span>
                      <span class="sched-log-detail" title={run.error || run.skipReason || ""}>
                        {run.error || run.skipReason || (linkedTask()?.cwd ? dirBasename(linkedTask()!.cwd) : "")}
                      </span>
                      <Show when={run.threadId}>
                        {(tid) => (
                          <button
                            type="button"
                            class="sched-open-thread-btn"
                            onClick={() => handleOpenThread(tid())}
                          >
                            打开会话 →
                          </button>
                        )}
                      </Show>
                    </div>
                  );
                }}
              </For>
            </Show>
          </div>
        }
      >
        <div class="sched-task-cards">
          <Show
            when={sortedListTasks().length > 0}
            fallback={
              <div class="sched-list-empty">
                <span>没有匹配当前筛选条件的定时任务</span>
              </div>
            }
          >
            <For each={sortedListTasks()}>
              {(task) => {
                const lastMeta = () =>
                  task.lastRunStatus ? RUN_STATUS_META[task.lastRunStatus] : null;
                const modelChip = () =>
                  `${task.session.agentKind === "antigravity" ? "Antigravity" : "Lyra"} · ${task.session.model?.trim() || "默认模型"}`;
                return (
                  <div
                    class={[
                      "sched-task-row",
                      {
                        paused: !task.enabled,
                        selected: selectedTaskId() === task.id,
                      },
                    ]}
                    style={{ "--task-color": colorCssVar(task.color) }}
                    onClick={() => selectTask(task.id)}
                  >
                    <label
                      class="sched-switch-wrap"
                      onClick={(e) => e.stopPropagation()}
                      title={task.enabled ? "暂停任务" : "启用任务"}
                    >
                      <input
                        type="checkbox"
                        role="switch"
                        class="sched-switch-input"
                        checked={task.enabled}
                        aria-label={task.enabled ? `暂停 ${task.name}` : `启用 ${task.name}`}
                        onChange={(e) => void handleToggle(task, e.currentTarget.checked)}
                      />
                      <span class="sched-switch-track" aria-hidden="true">
                        <span class="sched-switch-thumb" />
                      </span>
                    </label>

                    <div class="sched-task-row-main">
                      <div class="sched-task-row-top">
                        <span class="sched-task-row-name">{task.name}</span>
                        <span class="sched-task-row-rule">
                          <Show when={task.schedule.kind !== "once"}>
                            <IconRepeat size={11} />
                          </Show>
                          {formatScheduleRuleSummary(task.schedule)}
                        </span>
                        <Show when={task.enabled && task.nextRunAt}>
                          {(nextAt) => (
                            <span
                              class="sched-task-row-next"
                              title={formatMonthDayTime(nextAt())}
                            >
                              <IconStopwatch size={11} />
                              {formatRelativeCountdown(nextAt(), nowMs())}
                            </span>
                          )}
                        </Show>
                        <Show when={!task.enabled}>
                          <span class="sched-state-pill off">已暂停</span>
                        </Show>
                      </div>

                      <div class="sched-task-row-meta">
                        <span
                          class={["sched-task-row-dir", { invalid: !task.dirValid }]}
                          title={task.dirValid ? task.cwd : `目录不可用：${task.cwd}`}
                        >
                          <IconFolder size={12} />
                          <span>{dirBasename(task.cwd)}</span>
                          <Show when={!task.dirValid}>
                            <span class="sched-dir-warn-tag">目录不存在</span>
                          </Show>
                        </span>
                        <span class="sched-task-row-chip">{modelChip()}</span>
                        <Show when={task.session.worktree}>
                          <span class="sched-task-row-chip worktree">⎇ Worktree</span>
                        </Show>
                        <Show when={lastMeta()}>
                          {(meta) => (
                            <span class={["sched-status-badge", `tone-${meta().tone}`]}>
                              <Show when={meta().tone === "running"}>
                                <span class="spinner small" />
                              </Show>
                              上次：{meta().label}
                            </span>
                          )}
                        </Show>
                      </div>
                    </div>

                    <div
                      class="sched-task-row-actions"
                      onClick={(e) => e.stopPropagation()}
                    >
                      <Show when={task.lastThreadId}>
                        {(tid) => (
                          <button
                            type="button"
                            class="sched-inline-btn accent"
                            title="打开最近一次执行的会话"
                            onClick={() => handleOpenThread(tid())}
                          >
                            上次会话
                          </button>
                        )}
                      </Show>
                      <button
                        type="button"
                        class="sched-inline-btn"
                        disabled={!!runningNowIds()[task.id]}
                        onClick={() => void handleRunNow(task)}
                        title="立即运行"
                      >
                        <Show when={runningNowIds()[task.id]} fallback={<IconPlay size={12} />}>
                          <span class="spinner small" />
                        </Show>
                        运行
                      </button>
                      <button
                        type="button"
                        class="icon-btn"
                        title="编辑"
                        aria-label={`编辑 ${task.name}`}
                        onClick={() => openEditModal(task)}
                      >
                        <IconPencil size={14} />
                      </button>
                      <button
                        type="button"
                        class="icon-btn sched-danger-icon"
                        title="删除"
                        aria-label={`删除 ${task.name}`}
                        onClick={() => void handleDelete(task)}
                      >
                        <IconTrash size={14} />
                      </button>
                    </div>
                  </div>
                );
              }}
            </For>
          </Show>
        </div>
      </Show>
    </div>
  );

  const renderEmptyOnboarding = () => (
    <div class="sched-empty-stage">
      <div class="sched-empty-hero">
        <div class="sched-empty-orb" aria-hidden="true">
          <IconCalendar size={28} />
        </div>
        <h2>用日程表，让 Nova 按时开工</h2>
        <p>
          为项目配置单次或周期性定时任务。到达预定时间后，Nova 将自动在指定工作目录启动会话并执行你的指令。
        </p>
        <div class="sched-empty-cta">
          <button
            type="button"
            class="btn primary big"
            onClick={() => openCreateModal()}
          >
            <IconPlus size={15} />
            新建定时任务
          </button>
        </div>
      </div>

      <div class="sched-preset-section">
        <div class="sched-preset-title">快速起步模板 · 选择目录即刻创建</div>
        <div class="sched-preset-grid">
          <For each={SCHEDULE_PRESETS}>
            {(preset) => (
              <button
                type="button"
                class="sched-preset-card"
                style={{ "--task-color": colorCssVar(preset.color) }}
                onClick={() => void handleApplyPreset(preset)}
              >
                <div class="sched-preset-head">
                  <span class="sched-color-dot" aria-hidden="true" />
                  <strong>{preset.name}</strong>
                </div>
                <div class="sched-preset-sub">{preset.subtitle}</div>
                <p class="sched-preset-prompt">{preset.prompt}</p>
                <span class="sched-preset-action">选择目录并创建 →</span>
              </button>
            )}
          </For>
        </div>
      </div>
    </div>
  );

  return (
    <main class="sched-page" aria-label="日程表">
      <TitleBarPortal inline>
        <header class="schedule-header">
          <div class="schedule-header-title">
            <h1>日程表</h1>
            <span class="schedule-header-pill">{headerSummaryText()}</span>
          </div>
          <div class="schedule-header-actions">
            <button
              type="button"
              class="btn primary sched-header-new"
              onClick={() => openCreateModal()}
            >
              <IconPlus size={13} />
              新建任务
            </button>
          </div>
        </header>
      </TitleBarPortal>

      <div class="sched-toolbar">
        <div class="sched-toolbar-left">
          <Show when={viewMode() !== "list"}>
            <div class="sched-nav-group">
              <button
                type="button"
                class="sched-nav-btn"
                title="上一周期"
                aria-label="上一周期"
                onClick={() => stepPeriod(-1)}
              >
                <IconChevronLeft size={14} />
              </button>
              <button
                type="button"
                class="sched-today-btn"
                onClick={goToday}
                title="回到今天"
              >
                今天
              </button>
              <button
                type="button"
                class="sched-nav-btn"
                title="下一周期"
                aria-label="下一周期"
                onClick={() => stepPeriod(1)}
              >
                <IconChevronRight size={14} />
              </button>
            </div>
          </Show>
          <span class="sched-period-title">
            {formatPeriodHeading(viewMode(), anchorMs())}
          </span>
        </div>

        <div class="theme-seg sched-view-seg" role="tablist" aria-label="日程视图切换">
          <For each={VIEW_MODES}>
            {(m) => (
              <button
                type="button"
                role="tab"
                aria-selected={viewMode() === m.id ? "true" : "false"}
                class={["theme-seg-btn sched-view-btn", { active: viewMode() === m.id }]}
                onClick={() => setViewMode(m.id)}
              >
                {m.label}
              </button>
            )}
          </For>
        </div>

        <div class="sched-toolbar-right">
          <div class="sched-search-box">
            <IconSearch size={13} />
            <input
              type="search"
              placeholder="搜索任务或目录…"
              aria-label="搜索定时任务"
              value={searchQuery()}
              onInput={(e) => setSearchQuery(e.currentTarget.value)}
            />
            <Show when={searchQuery()}>
              <button
                type="button"
                class="sched-search-clear"
                aria-label="清空搜索"
                onClick={() => setSearchQuery("")}
              >
                <IconX size={12} />
              </button>
            </Show>
          </div>

          <Show when={uniqueDirs().length > 1}>
            <select
              class="sched-dir-select"
              aria-label="按目录筛选"
              value={dirFilter()}
              onChange={(e) => setDirFilter(e.currentTarget.value)}
            >
              <option value="">全部目录</option>
              <For each={uniqueDirs()}>
                {(dir) => (
                  <option value={dir} title={dir}>
                    {dirBasename(dir)}
                  </option>
                )}
              </For>
            </select>
          </Show>

          <button
            type="button"
            class={["sched-filter-chip", { active: showPaused() }]}
            aria-pressed={showPaused() ? "true" : "false"}
            title={showPaused() ? "点击隐藏已暂停任务" : "点击显示已暂停任务"}
            onClick={() => setShowPaused((v) => !v)}
          >
            显示已暂停
            <Show when={pausedCount() > 0}>
              <em>{pausedCount()}</em>
            </Show>
          </button>

          <button
            type="button"
            class="icon-btn"
            title="刷新日程"
            aria-label="刷新日程"
            disabled={loading()}
            onClick={() => void refreshAll()}
          >
            <IconRefresh size={14} />
          </button>
        </div>
      </div>

      <Show when={loadError()}>
        <div class="sched-error-banner" role="alert">
          <span>日程读取失败：{loadError()}</span>
          <button type="button" class="sched-link-btn" onClick={() => void refreshAll()}>
            重试
          </button>
        </div>
      </Show>

      <Show when={tasks().length > 0 && filteredTasks().length === 0}>
        <div class="sched-filter-empty-bar">
          <span>当前筛选条件下没有匹配的定时任务</span>
          <button
            type="button"
            class="sched-link-btn"
            onClick={() => {
              setSearchQuery("");
              setDirFilter("");
              setShowPaused(true);
            }}
          >
            重置筛选
          </button>
        </div>
      </Show>

      <div class="sched-body">
        <div class="sched-stage">
          <Show
            when={!loading() || tasks().length > 0}
            fallback={
              <div class="sched-loading-state">
                <span class="spinner" />
                <span>正在加载日程表…</span>
              </div>
            }
          >
            <Show when={tasks().length > 0} fallback={renderEmptyOnboarding()}>
              <Show when={viewMode() === "week"}>{renderWeekView()}</Show>
              <Show when={viewMode() === "day"}>{renderDayView()}</Show>
              <Show when={viewMode() === "month"}>{renderMonthView()}</Show>
              <Show when={viewMode() === "list"}>{renderListView()}</Show>
            </Show>
          </Show>
        </div>

        <Show when={selectedTask()}>
          {(task) => (
            <ScheduleInspector
              task={task()}
              focusedAt={focusedOccurrenceAt()}
              runs={selectedTaskRuns()}
              runsLoading={runsLoading()}
              runningNow={!!runningNowIds()[task().id]}
              nowMs={nowMs()}
              onClose={() => {
                setSelectedTaskId(null);
                setFocusedOccurrenceAt(null);
              }}
              onToggle={(t, enabled) => void handleToggle(t, enabled)}
              onRunNow={(t) => void handleRunNow(t)}
              onEdit={openEditModal}
              onDelete={(t) => void handleDelete(t)}
              onOpenThread={handleOpenThread}
              onRefreshRuns={() => void refreshSelectedRuns(task().id)}
            />
          )}
        </Show>
      </div>

      <Show when={overflowPopover()} keyed>
        {(pop) => (
          <div
            class="sched-overflow-pop"
            style={{ left: `${pop.x}px`, top: `${pop.y}px` }}
            role="dialog"
            aria-label={pop.title}
          >
            <div class="sched-overflow-pop-head">
              <span>{pop.title}</span>
              <button
                type="button"
                class="icon-btn"
                aria-label="关闭"
                onClick={() => setOverflowPopover(null)}
              >
                <IconX size={13} />
              </button>
            </div>
            <div class="sched-overflow-pop-list">
              <For each={pop.items}>
                {(occ) => (
                  <button
                    type="button"
                    class={["sched-overflow-item", { paused: !occ.task.enabled }]}
                    style={{ "--task-color": colorCssVar(occ.task.color) }}
                    onClick={() => selectTask(occ.taskId, occ.at)}
                  >
                    <span class="sched-color-dot sm" aria-hidden="true" />
                    <span class="sched-overflow-time">{formatShortTime(occ.at)}</span>
                    <span class="sched-overflow-name">{occ.task.name}</span>
                    <span class="sched-overflow-dir">{dirBasename(occ.task.cwd)}</span>
                  </button>
                )}
              </For>
            </div>
          </div>
        )}
      </Show>

      <ScheduleTaskModal
        open={modalOpen()}
        task={editingTask()}
        initialDateMs={modalInitialDateMs()}
        onClose={() => {
          setModalOpen(false);
          setEditingTask(null);
          setModalInitialDateMs(null);
        }}
        onSaved={handleModalSaved}
        onDeleted={handleModalDeleted}
      />
    </main>
  );
}
