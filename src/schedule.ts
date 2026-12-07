import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type ScheduleColor = "accent" | "cyan" | "green" | "violet" | "amber" | "tea";

export type ScheduleRule =
  | { kind: "once"; runAt: number }
  | { kind: "interval"; everyMinutes: number; anchorAt?: number | null }
  | { kind: "daily"; hour: number; minute: number; weekdaysOnly?: boolean }
  | { kind: "weekly"; daysOfWeek: number[]; hour: number; minute: number }
  | { kind: "monthly"; dayOfMonth: number | "last"; hour: number; minute: number }
  | { kind: "cron"; expression: string };

export interface ScheduleSessionConfig {
  autoMode?: boolean;
  agentKind: "lyra" | "antigravity";
  model?: string | null;
  mode?: "build" | "plan";
  reasoningEffort?: string | null;
  worktree?: boolean;
  worktreeBase?: string | null;
  ephemeral?: boolean;
}

export type MisfirePolicy = "skip" | "catch_up_once";
export type ConcurrencyPolicy = "skip" | "allow_parallel";
export type ScheduleRunStatus = "launching" | "running" | "succeeded" | "failed" | "skipped";
export type ScheduleRunTrigger = "scheduled" | "manual" | "catch_up";

export interface ScheduleTaskInput {
  name: string;
  color: ScheduleColor;
  enabled: boolean;
  cwd: string;
  prompt: string;
  schedule: ScheduleRule;
  session: ScheduleSessionConfig;
  misfirePolicy: MisfirePolicy;
  concurrencyPolicy: ConcurrencyPolicy;
}

export interface ScheduledTask extends ScheduleTaskInput {
  id: string;
  createdAt: number;
  updatedAt: number;
  nextRunAt: number | null;
  lastRunAt: number | null;
  lastRunStatus: ScheduleRunStatus | null;
  lastThreadId: string | null;
  dirValid: boolean;
}

export interface ScheduleRunRecord {
  id: string;
  taskId: string;
  taskName: string;
  scheduledFor: number;
  startedAt: number;
  finishedAt: number | null;
  trigger: ScheduleRunTrigger;
  status: ScheduleRunStatus;
  threadId: string | null;
  error: string | null;
  skipReason: string | null;
}

export interface ScheduleOccurrence {
  taskId: string;
  at: number;
  run: ScheduleRunRecord | null;
}

export interface SchedulePreviewResult {
  ok: boolean;
  nextRuns: number[];
  humanText: string;
  error: string | null;
}

export type ScheduleViewMode = "week" | "day" | "month" | "list";

export const EV_SCHEDULE_CHANGED = "schedule:changed";
export const EV_SCHEDULE_RUN_UPDATED = "schedule:run_updated";

export const SCHEDULE_COLORS: ReadonlyArray<{
  id: ScheduleColor;
  label: string;
  cssVar: string;
}> = [
  { id: "accent", label: "星蓝", cssVar: "var(--accent)" },
  { id: "cyan", label: "晴青", cssVar: "var(--cyan)" },
  { id: "green", label: "翡翠", cssVar: "var(--green)" },
  { id: "violet", label: "鸢尾", cssVar: "var(--violet)" },
  { id: "amber", label: "琥珀", cssVar: "var(--amber)" },
  { id: "tea", label: "暖陶", cssVar: "var(--tea)" },
] as const;

export const WEEKDAY_SHORT = ["一", "二", "三", "四", "五", "六", "日"] as const;
export const WEEKDAY_FULL = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"] as const;

export const RUN_STATUS_META: Record<
  ScheduleRunStatus,
  { label: string; tone: "running" | "ok" | "error" | "warn" }
> = {
  launching: { label: "启动中", tone: "running" },
  running: { label: "运行中", tone: "running" },
  succeeded: { label: "已完成", tone: "ok" },
  failed: { label: "失败", tone: "error" },
  skipped: { label: "已跳过", tone: "warn" },
};

export const RUN_TRIGGER_LABEL: Record<ScheduleRunTrigger, string> = {
  scheduled: "定时",
  manual: "手动",
  catch_up: "补跑",
};

export interface SchedulePresetTemplate {
  id: string;
  name: string;
  subtitle: string;
  color: ScheduleColor;
  prompt: string;
  schedule: ScheduleRule;
}

export const SCHEDULE_PRESETS: readonly SchedulePresetTemplate[] = [
  {
    id: "daily-brief",
    name: "每日代码晨检",
    subtitle: "工作日 09:00 · 检查变更与待办",
    color: "accent",
    prompt: "检查当前仓库昨日提交、未提交改动与未解决的 TODO / FIXME，整理一份简明的今日开发巡检简报。",
    schedule: { kind: "daily", hour: 9, minute: 0, weekdaysOnly: true },
  },
  {
    id: "weekly-audit",
    name: "每周依赖与测试巡检",
    subtitle: "每周一 10:00 · 跑关键检查并汇总风险",
    color: "cyan",
    prompt: "运行项目测试与类型检查，核查依赖版本与潜在安全或过时警告，汇总需要优先处理的问题清单。",
    schedule: { kind: "weekly", daysOfWeek: [1], hour: 10, minute: 0 },
  },
  {
    id: "evening-digest",
    name: "每日研发日报整理",
    subtitle: "工作日 18:00 · 汇总当日进展",
    color: "violet",
    prompt: "基于今天仓库的提交记录与改动文件，按「已完成 / 进行中 / 明日计划」格式整理今日开发小结。",
    schedule: { kind: "daily", hour: 18, minute: 0, weekdaysOnly: true },
  },
];

// ======================== Tauri IPC ========================

export function scheduleList(): Promise<ScheduledTask[]> {
  return invoke<ScheduledTask[]>("schedule_list");
}

export function scheduleCreate(input: ScheduleTaskInput): Promise<ScheduledTask> {
  return invoke<ScheduledTask>("schedule_create", { input });
}

export function scheduleUpdate(id: string, input: ScheduleTaskInput): Promise<ScheduledTask> {
  return invoke<ScheduledTask>("schedule_update", { id, input });
}

export function scheduleDelete(id: string): Promise<void> {
  return invoke<void>("schedule_delete", { id });
}

export function scheduleToggle(id: string, enabled: boolean): Promise<ScheduledTask> {
  return invoke<ScheduledTask>("schedule_toggle", { id, enabled });
}

export function scheduleRunNow(id: string): Promise<ScheduleRunRecord> {
  return invoke<ScheduleRunRecord>("schedule_run_now", { id });
}

export function scheduleListRuns(
  taskId?: string | null,
  limit?: number | null,
): Promise<ScheduleRunRecord[]> {
  return invoke<ScheduleRunRecord[]>("schedule_list_runs", {
    taskId: taskId ?? null,
    limit: limit ?? null,
  });
}

export function scheduleOccurrences(
  fromMs: number,
  toMs: number,
): Promise<ScheduleOccurrence[]> {
  return invoke<ScheduleOccurrence[]>("schedule_occurrences", { fromMs, toMs });
}

export function schedulePreviewNext(
  schedule: ScheduleRule,
  count?: number | null,
): Promise<SchedulePreviewResult> {
  return invoke<SchedulePreviewResult>("schedule_preview_next", {
    schedule,
    count: count ?? null,
  });
}

export function onScheduleChanged(cb: () => void): Promise<() => void> {
  return listen(EV_SCHEDULE_CHANGED, () => cb());
}

export function onScheduleRunUpdated(
  cb: (run: ScheduleRunRecord) => void,
): Promise<() => void> {
  return listen<ScheduleRunRecord>(EV_SCHEDULE_RUN_UPDATED, (event) => {
    if (event.payload) cb(event.payload);
  });
}

// ======================== Formatting & Helpers ========================

function pad2(n: number): string {
  return String(Math.max(0, Math.floor(n))).padStart(2, "0");
}

export function colorCssVar(color: ScheduleColor): string {
  return SCHEDULE_COLORS.find((c) => c.id === color)?.cssVar ?? "var(--accent)";
}

export function dirBasename(cwd: string): string {
  const cleaned = cwd.replace(/[\\/]+$/, "");
  if (!cleaned) return cwd || "未选择目录";
  return cleaned.split(/[\\/]/).pop() || cleaned;
}

export function formatShortTime(ms: number): string {
  const d = new Date(ms);
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

export function formatMonthDayTime(ms: number): string {
  const d = new Date(ms);
  return `${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

export function formatFullDateTime(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

export function formatFriendlyRunTime(ms: number, nowMs = Date.now()): string {
  const todayStart = startOfLocalDay(nowMs);
  const targetDay = startOfLocalDay(ms);
  const diffDays = Math.round((targetDay - todayStart) / 86_400_000);
  const time = formatShortTime(ms);
  if (diffDays === 0) return `今天 ${time}`;
  if (diffDays === 1) return `明天 ${time}`;
  if (diffDays === -1) return `昨天 ${time}`;
  if (diffDays > 1 && diffDays < 7) {
    const dow = weekdayIndexMon0(ms);
    return `${WEEKDAY_FULL[dow]} ${time}`;
  }
  const d = new Date(ms);
  const now = new Date(nowMs);
  if (d.getFullYear() === now.getFullYear()) {
    return `${d.getMonth() + 1}月${d.getDate()}日 ${time}`;
  }
  return `${d.getFullYear()}年${d.getMonth() + 1}月${d.getDate()}日 ${time}`;
}

export function formatScheduleRuleSummary(rule: ScheduleRule): string {
  switch (rule.kind) {
    case "once":
      return `单次 · ${formatMonthDayTime(rule.runAt)}`;
    case "interval": {
      const m = Math.max(1, Math.round(rule.everyMinutes));
      if (m % 60 === 0 && m >= 60) {
        const h = m / 60;
        return `每 ${h} 小时`;
      }
      if (m > 60) {
        const h = Math.floor(m / 60);
        const rem = m % 60;
        return `每 ${h} 小时 ${rem} 分钟`;
      }
      return `每 ${m} 分钟`;
    }
    case "daily": {
      const hm = `${pad2(rule.hour)}:${pad2(rule.minute)}`;
      return rule.weekdaysOnly ? `工作日 ${hm}` : `每天 ${hm}`;
    }
    case "weekly": {
      const hm = `${pad2(rule.hour)}:${pad2(rule.minute)}`;
      const unique = [...new Set(rule.daysOfWeek)]
        .filter((d) => d >= 1 && d <= 7)
        .sort((a, b) => a - b);
      if (unique.length === 7) return `每天 ${hm}`;
      if (unique.length === 5 && unique.join(",") === "1,2,3,4,5") return `工作日 ${hm}`;
      if (unique.length === 2 && unique.join(",") === "6,7") return `周末 ${hm}`;
      if (unique.length === 0) return `每周 ${hm}`;
      const names = unique.map((d) => WEEKDAY_SHORT[d - 1]).join("、");
      return `每周${names} ${hm}`;
    }
    case "monthly": {
      const hm = `${pad2(rule.hour)}:${pad2(rule.minute)}`;
      const dayLabel = rule.dayOfMonth === "last" ? "最后一天" : `${rule.dayOfMonth}日`;
      return `每月${dayLabel} ${hm}`;
    }
    case "cron":
      return `Cron · ${rule.expression.trim() || "* * * * *"}`;
  }
}

export function formatRelativeCountdown(targetMs: number, nowMs = Date.now()): string {
  const diff = targetMs - nowMs;
  if (diff <= 0) return "即将触发";
  const mins = Math.ceil(diff / 60_000);
  if (mins < 60) return `${mins} 分钟后`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  if (hours < 24) {
    return remMins > 0 ? `${hours} 小时 ${remMins} 分后` : `${hours} 小时后`;
  }
  const days = Math.floor(hours / 24);
  const remHours = hours % 24;
  if (days < 14) {
    return remHours > 0 ? `${days} 天 ${remHours} 小时后` : `${days} 天后`;
  }
  return formatFriendlyRunTime(targetMs, nowMs);
}

export function formatDuration(
  startedAt: number,
  finishedAt: number | null,
  nowMs = Date.now(),
): string {
  const end = finishedAt ?? nowMs;
  const secs = Math.max(0, Math.round((end - startedAt) / 1000));
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  const remSecs = secs % 60;
  if (mins < 60) return remSecs > 0 ? `${mins}m ${remSecs}s` : `${mins}m`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  return remMins > 0 ? `${hours}h ${remMins}m` : `${hours}h`;
}

/**
 * 判断任务是否属于「高频任务」（约每日 > 8 次触发），
 * 在周/日时间网格中归入顶部高频任务轨，避免数十张卡片叠满时间轴。
 */
export function isFrequentTask(rule: ScheduleRule): boolean {
  if (rule.kind === "interval") {
    return rule.everyMinutes < 180;
  }
  if (rule.kind === "cron") {
    const parts = rule.expression.trim().split(/\s+/);
    if (parts.length !== 5) return false;
    const [minField, hourField] = parts;
    const hourCount = estimateCronFieldCount(hourField, 24);
    const minCount = estimateCronFieldCount(minField, 60);
    return hourCount * minCount > 8;
  }
  return false;
}

function estimateCronFieldCount(field: string, span: number): number {
  if (!field) return 1;
  if (field === "*") return span;
  let total = 0;
  for (const part of field.split(",")) {
    const [rangePart, stepPart] = part.split("/");
    const step = stepPart ? Math.max(1, Number.parseInt(stepPart, 10) || 1) : 1;
    if (rangePart === "*") {
      total += Math.ceil(span / step);
    } else if (rangePart.includes("-")) {
      const [a, b] = rangePart.split("-").map((v) => Number.parseInt(v, 10));
      if (Number.isFinite(a) && Number.isFinite(b) && b >= a) {
        total += Math.floor((b - a) / step) + 1;
      } else {
        total += 1;
      }
    } else {
      total += 1;
    }
  }
  return Math.max(1, total);
}

export function defaultTaskInput(prefill?: {
  runAt?: number;
  cwd?: string;
  name?: string;
  prompt?: string;
  schedule?: ScheduleRule;
  color?: ScheduleColor;
}): ScheduleTaskInput {
  const now = new Date();
  const nextHour = new Date(now.getTime());
  nextHour.setMinutes(0, 0, 0);
  nextHour.setHours(nextHour.getHours() + 1);
  const targetMs = prefill?.runAt ?? nextHour.getTime();
  const targetDate = new Date(targetMs);

  const schedule: ScheduleRule =
    prefill?.schedule ??
    (prefill?.runAt != null
      ? { kind: "once", runAt: targetMs }
      : {
          kind: "daily",
          hour: targetDate.getHours(),
          minute: targetDate.getMinutes(),
          weekdaysOnly: false,
        });

  return {
    name: prefill?.name ?? "",
    color: prefill?.color ?? "accent",
    enabled: true,
    cwd: prefill?.cwd ?? "",
    prompt: prefill?.prompt ?? "",
    schedule,
    session: {
      autoMode: false,
      agentKind: "lyra",
      model: null,
      mode: "build",
      reasoningEffort: null,
      worktree: false,
      worktreeBase: null,
      ephemeral: false,
    },
    misfirePolicy: "skip",
    concurrencyPolicy: "skip",
  };
}

// ======================== Calendar Grid & Lane Math ========================

/** 本地周内索引：0 = 周一 .. 6 = 周日 */
export function weekdayIndexMon0(ms: number): number {
  return (new Date(ms).getDay() + 6) % 7;
}

export function startOfLocalDay(ms: number): number {
  const d = new Date(ms);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
}

export function addLocalDays(ms: number, days: number): number {
  const d = new Date(ms);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate() + days).getTime();
}

export function addLocalMonths(ms: number, months: number): number {
  const d = new Date(ms);
  return new Date(d.getFullYear(), d.getMonth() + months, 1).getTime();
}

export function isSameLocalDay(a: number, b: number): boolean {
  const da = new Date(a);
  const db = new Date(b);
  return (
    da.getFullYear() === db.getFullYear() &&
    da.getMonth() === db.getMonth() &&
    da.getDate() === db.getDate()
  );
}

export function getDayBounds(anchorMs: number): {
  fromMs: number;
  toMs: number;
  dayStart: number;
} {
  const dayStart = startOfLocalDay(anchorMs);
  return {
    dayStart,
    fromMs: dayStart,
    toMs: addLocalDays(dayStart, 1),
  };
}

export function getWeekBounds(anchorMs: number): {
  fromMs: number;
  toMs: number;
  days: number[];
} {
  const dayStart = startOfLocalDay(anchorMs);
  const offset = weekdayIndexMon0(dayStart);
  const monday = addLocalDays(dayStart, -offset);
  const days = Array.from({ length: 7 }, (_, i) => addLocalDays(monday, i));
  return {
    fromMs: monday,
    toMs: addLocalDays(monday, 7),
    days,
  };
}

export interface MonthGridCell {
  dayStart: number;
  dateNum: number;
  inMonth: boolean;
  isToday: boolean;
}

export function getMonthGridBounds(
  anchorMs: number,
  nowMs = Date.now(),
): {
  fromMs: number;
  toMs: number;
  year: number;
  month: number;
  cells: MonthGridCell[];
} {
  const d = new Date(anchorMs);
  const year = d.getFullYear();
  const month = d.getMonth();
  const firstOfMonth = new Date(year, month, 1).getTime();
  const lead = weekdayIndexMon0(firstOfMonth);
  const gridStart = addLocalDays(firstOfMonth, -lead);
  const todayStart = startOfLocalDay(nowMs);
  const cells: MonthGridCell[] = Array.from({ length: 42 }, (_, i) => {
    const dayStart = addLocalDays(gridStart, i);
    const cd = new Date(dayStart);
    return {
      dayStart,
      dateNum: cd.getDate(),
      inMonth: cd.getMonth() === month && cd.getFullYear() === year,
      isToday: dayStart === todayStart,
    };
  });
  return {
    fromMs: gridStart,
    toMs: addLocalDays(gridStart, 42),
    year,
    month,
    cells,
  };
}

export function getIsoWeekNumber(ms: number): number {
  const d = new Date(ms);
  const utc = new Date(Date.UTC(d.getFullYear(), d.getMonth(), d.getDate()));
  const dayNum = utc.getUTCDay() || 7;
  utc.setUTCDate(utc.getUTCDate() + 4 - dayNum);
  const yearStart = new Date(Date.UTC(utc.getUTCFullYear(), 0, 1));
  return Math.ceil(((utc.getTime() - yearStart.getTime()) / 86_400_000 + 1) / 7);
}

export function formatPeriodHeading(mode: ScheduleViewMode, anchorMs: number): string {
  const d = new Date(anchorMs);
  if (mode === "day") {
    const dow = WEEKDAY_FULL[weekdayIndexMon0(anchorMs)];
    return `${d.getFullYear()}年${d.getMonth() + 1}月${d.getDate()}日 · ${dow}`;
  }
  if (mode === "month") {
    return `${d.getFullYear()}年${d.getMonth() + 1}月`;
  }
  if (mode === "week") {
    const { days } = getWeekBounds(anchorMs);
    const first = new Date(days[0]);
    const last = new Date(days[6]);
    const weekNum = getIsoWeekNumber(days[0]);
    if (first.getMonth() === last.getMonth()) {
      return `${first.getFullYear()}年${first.getMonth() + 1}月 · 第${weekNum}周`;
    }
    return `${first.getFullYear()}年${first.getMonth() + 1}月–${last.getMonth() + 1}月 · 第${weekNum}周`;
  }
  return "全部定时任务";
}

export interface PositionedOccurrence<T> {
  item: T;
  /** 距离当日 00:00 的分钟数 (0..1440) */
  startMinutes: number;
  lane: number;
  laneCount: number;
}

export interface OverflowCluster<T> {
  /** 重叠块锚点分钟数 */
  startMinutes: number;
  hidden: T[];
}

export interface DayLaneLayout<T> {
  visible: PositionedOccurrence<T>[];
  overflows: OverflowCluster<T>[];
}

/**
 * 为单日时间网格内的事件块分配并排泳道：
 * - 在 `slotDurationMinutes` 视觉窗口内重叠的事件分配不同 lane
 * - 最多并排 `maxLanes` 列（默认 3），超出部分收进同时间簇的 `+N` 溢出徽章
 */
export function assignOccurrenceLanes<T extends { at: number }>(
  items: readonly T[],
  dayStartMs: number,
  slotDurationMinutes = 45,
  maxLanes = 3,
): DayLaneLayout<T> {
  if (items.length === 0) return { visible: [], overflows: [] };

  const sorted = items
    .map((item) => ({
      item,
      startMinutes: Math.max(0, Math.min(1439, (item.at - dayStartMs) / 60_000)),
    }))
    .sort((a, b) => a.startMinutes - b.startMinutes);

  // 将时间窗口相互交叠的事件划为独立簇
  const clusters: Array<typeof sorted> = [];
  let current: typeof sorted = [];
  let clusterEnd = -1;
  for (const entry of sorted) {
    if (current.length === 0 || entry.startMinutes < clusterEnd) {
      current.push(entry);
      clusterEnd = Math.max(clusterEnd, entry.startMinutes + slotDurationMinutes);
    } else {
      clusters.push(current);
      current = [entry];
      clusterEnd = entry.startMinutes + slotDurationMinutes;
    }
  }
  if (current.length > 0) clusters.push(current);

  const visible: PositionedOccurrence<T>[] = [];
  const overflows: OverflowCluster<T>[] = [];

  for (const cluster of clusters) {
    const laneEnds: number[] = [];
    const placed: Array<{ item: T; startMinutes: number; lane: number }> = [];
    const overflowItems: T[] = [];

    for (const entry of cluster) {
      let chosenLane = -1;
      for (let lane = 0; lane < laneEnds.length; lane += 1) {
        if (laneEnds[lane] <= entry.startMinutes) {
          chosenLane = lane;
          break;
        }
      }
      if (chosenLane === -1 && laneEnds.length < maxLanes) {
        chosenLane = laneEnds.length;
        laneEnds.push(0);
      }
      if (chosenLane !== -1) {
        laneEnds[chosenLane] = entry.startMinutes + slotDurationMinutes;
        placed.push({ item: entry.item, startMinutes: entry.startMinutes, lane: chosenLane });
      } else {
        overflowItems.push(entry.item);
      }
    }

    const laneCount = Math.max(1, laneEnds.length);
    for (const p of placed) {
      visible.push({ ...p, laneCount });
    }
    if (overflowItems.length > 0) {
      overflows.push({
        startMinutes: cluster[0].startMinutes,
        hidden: overflowItems,
      });
    }
  }

  return { visible, overflows };
}
