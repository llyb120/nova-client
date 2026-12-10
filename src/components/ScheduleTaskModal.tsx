import { confirm, open as openDialog } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, For, onSettled, Show } from "solid-js";
import { api } from "../ipc";
import {
  defaultTaskInput,
  formatFriendlyRunTime,
  formatFullDateTime,
  formatScheduleRuleSummary,
  SCHEDULE_COLORS,
  scheduleCreate,
  scheduleDelete,
  schedulePreviewNext,
  scheduleRunNow,
  scheduleUpdate,
  WEEKDAY_SHORT,
  type ConcurrencyPolicy,
  type MisfirePolicy,
  type ScheduleColor,
  type SchedulePreviewResult,
  type ScheduleRule,
  type ScheduleTaskInput,
  type ScheduledTask,
} from "../schedule";
import { enabledAgentKinds, openThread, setView, showToast, state } from "../store";
import { isSupportedAgentKind, type AgentKind } from "../types";
import { agentLabel } from "../utils";
import { ModelPicker } from "./ConfigSelects";
import {
  IconCalendar,
  IconCheck,
  IconChevron,
  IconFolder,
  IconPlay,
  IconTrash,
  IconX,
} from "./icons";
import { ProjectPicker } from "./ProjectPicker";
import "./ScheduleTaskModal.css";

export interface ScheduleTaskModalProps {
  open: boolean;
  task: ScheduledTask | null;
  initialDateMs?: number | null;
  onClose: () => void;
  onSaved: (task: ScheduledTask, runAfterSave?: boolean) => void;
  onDeleted?: (taskId: string) => void;
}

type RuleKind = ScheduleRule["kind"];

const RULE_TABS: readonly { kind: RuleKind; label: string }[] = [
  { kind: "once", label: "单次" },
  { kind: "interval", label: "间隔" },
  { kind: "daily", label: "每天" },
  { kind: "weekly", label: "每周" },
  { kind: "monthly", label: "每月" },
  { kind: "cron", label: "Cron" },
];

const CRON_PRESETS: readonly { label: string; expr: string }[] = [
  { label: "每小时整点", expr: "0 * * * *" },
  { label: "工作日 09:00", expr: "0 9 * * 1-5" },
  { label: "每周一 10:00", expr: "0 10 * * 1" },
  { label: "每月1日 09:00", expr: "0 9 1 * *" },
];

const MONTH_DAYS = Array.from({ length: 31 }, (_, i) => i + 1);

function pad2(n: number): string {
  return String(Math.max(0, Math.floor(n))).padStart(2, "0");
}

function toLocalDateInput(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
}

function toLocalTimeInput(ms: number): string {
  const d = new Date(ms);
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

function parseLocalDateTime(dateStr: string, timeStr: string): number | null {
  const dm = /^(\d{4})-(\d{2})-(\d{2})$/.exec(dateStr.trim());
  const tm = /^(\d{2}):(\d{2})$/.exec(timeStr.trim());
  if (!dm || !tm) return null;
  const year = Number(dm[1]);
  const month = Number(dm[2]);
  const day = Number(dm[3]);
  const hour = Number(tm[1]);
  const minute = Number(tm[2]);
  if (month < 1 || month > 12 || day < 1 || day > 31 || hour > 23 || minute > 59) return null;
  const d = new Date(year, month - 1, day, hour, minute, 0, 0);
  if (
    Number.isNaN(d.getTime()) ||
    d.getFullYear() !== year ||
    d.getMonth() !== month - 1 ||
    d.getDate() !== day
  ) {
    return null;
  }
  return d.getTime();
}

function parseHourMinute(timeStr: string): { hour: number; minute: number } {
  const m = /^(\d{1,2}):(\d{2})$/.exec(timeStr.trim());
  if (!m) return { hour: 9, minute: 0 };
  const hour = Math.min(23, Math.max(0, Number(m[1]) || 0));
  const minute = Math.min(59, Math.max(0, Number(m[2]) || 0));
  return { hour, minute };
}

function swatchCssValue(cssVar: string): string {
  if (cssVar.startsWith("var(")) return cssVar;
  return `var(${cssVar.startsWith("--") ? cssVar : `--${cssVar}`})`;
}

function weekdayMon1(ms: number): number {
  const js = new Date(ms).getDay(); // 0=Sun..6=Sat
  return js === 0 ? 7 : js;
}

function localTimeZoneLabel(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || "本地时区";
  } catch {
    return "本地时区";
  }
}

function nextRoundedHourMs(): number {
  const d = new Date();
  d.setMinutes(0, 0, 0);
  d.setHours(d.getHours() + 1);
  return d.getTime();
}

function ScheduleTaskModalContent(props: Omit<ScheduleTaskModalProps, "open">) {
  const isEdit = () => Boolean(props.task?.id);
  const localTz = localTimeZoneLabel();

  const [name, setName] = createSignal("");
  const [color, setColor] = createSignal<ScheduleColor>("accent");
  const [cwd, setCwd] = createSignal("");
  const [prompt, setPrompt] = createSignal("");

  // 规则各分支独立保存草稿，切换类型不丢失输入
  const [ruleKind, setRuleKind] = createSignal<RuleKind>("daily");
  const [onceDate, setOnceDate] = createSignal("");
  const [onceTime, setOnceTime] = createSignal("09:00");
  const [intervalValue, setIntervalValue] = createSignal(60);
  const [intervalUnit, setIntervalUnit] = createSignal<"minutes" | "hours">("minutes");
  const [intervalAnchorAt, setIntervalAnchorAt] = createSignal<number | null>(null);
  const [recurringTime, setRecurringTime] = createSignal("09:00");
  const [weekdaysOnly, setWeekdaysOnly] = createSignal(false);
  const [weeklyDays, setWeeklyDays] = createSignal<number[]>([1, 2, 3, 4, 5]);
  const [monthlyMode, setMonthlyMode] = createSignal<"day" | "last">("day");
  const [monthlyDay, setMonthlyDay] = createSignal(1);
  const [cronExpr, setCronExpr] = createSignal("0 9 * * 1-5");

  // 高级会话选项
  const [advancedOpen, setAdvancedOpen] = createSignal(false);
  const [agentKind, setAgentKind] = createSignal<"lyra" | "antigravity">("lyra");
  const [model, setModel] = createSignal("");
  const [reasoningEffort, setReasoningEffort] = createSignal<string | null>(null);
  const [worktree, setWorktree] = createSignal(false);
  const [worktreeBase, setWorktreeBase] = createSignal("");
  const [ephemeral, setEphemeral] = createSignal(false);
  const [misfirePolicy, setMisfirePolicy] = createSignal<MisfirePolicy>("skip");
  const [concurrencyPolicy, setConcurrencyPolicy] = createSignal<ConcurrencyPolicy>("skip");
  const [enabled, setEnabled] = createSignal(true);

  // 运行时校验与预览状态
  const [dirState, setDirState] = createSignal<"empty" | "checking" | "valid" | "invalid">("empty");
  const [cwdIsGitRepo, setCwdIsGitRepo] = createSignal<boolean | null>(null);
  const [branches, setBranches] = createSignal<string[]>([]);
  const [preview, setPreview] = createSignal<SchedulePreviewResult | null>(null);
  const [previewLoading, setPreviewLoading] = createSignal(false);
  const [previewError, setPreviewError] = createSignal("");

  const [saving, setSaving] = createSignal(false);
  const [deleting, setDeleting] = createSignal(false);
  const [submitError, setSubmitError] = createSignal("");
  const busy = () => saving() || deleting();

  let nameInputRef: HTMLInputElement | undefined;

  const availableAgentKinds = createMemo<AgentKind[]>(() => {
    const enabledKinds = enabledAgentKinds().filter(isSupportedAgentKind);
    return enabledKinds.length > 0 ? enabledKinds : ["lyra"];
  });

  const hydrateFromProps = () => {
    const t = props.task;
    const seedMs = props.initialDateMs ?? nextRoundedHourMs();
    const defaultCwd = state.projects.find((p) => !p.worktree)?.path ?? state.projects[0]?.path ?? "";
    const base: ScheduleTaskInput = t
      ? {
          name: t.name,
          color: t.color,
          enabled: t.enabled,
          cwd: t.cwd,
          prompt: t.prompt,
          schedule: t.schedule,
          session: t.session,
          misfirePolicy: t.misfirePolicy,
          concurrencyPolicy: t.concurrencyPolicy,
        }
      : defaultTaskInput({
          runAt: props.initialDateMs ?? undefined,
          cwd: defaultCwd,
        });

    setName(base.name);
    setColor(base.color);
    setCwd(base.cwd);
    setPrompt(base.prompt);
    setEnabled(base.enabled);
    setMisfirePolicy(base.misfirePolicy);
    setConcurrencyPolicy(base.concurrencyPolicy);

    const preferredKind = base.session.agentKind === "antigravity" ? "antigravity" : "lyra";
    setAgentKind(preferredKind);
    setModel(base.session.model ?? "");
    setReasoningEffort(base.session.reasoningEffort ?? null);
    setWorktree(Boolean(base.session.worktree));
    setWorktreeBase(base.session.worktreeBase ?? "");
    setEphemeral(Boolean(base.session.ephemeral));

    // 默认值先按 seedMs 初始化，再按实际 rule 覆盖
    setOnceDate(toLocalDateInput(seedMs));
    setOnceTime(toLocalTimeInput(seedMs));
    setRecurringTime(toLocalTimeInput(seedMs));
    setWeekdaysOnly(false);
    setWeeklyDays(props.initialDateMs != null ? [weekdayMon1(seedMs)] : [1, 2, 3, 4, 5]);
    setMonthlyMode("day");
    setMonthlyDay(new Date(seedMs).getDate());
    setIntervalValue(60);
    setIntervalUnit("minutes");
    setIntervalAnchorAt(null);
    setCronExpr("0 9 * * 1-5");

    const rule = base.schedule;
    setRuleKind(rule.kind);
    switch (rule.kind) {
      case "once":
        setOnceDate(toLocalDateInput(rule.runAt));
        setOnceTime(toLocalTimeInput(rule.runAt));
        setRecurringTime(toLocalTimeInput(rule.runAt));
        break;
      case "interval": {
        const mins = Math.max(1, Math.round(rule.everyMinutes));
        if (mins >= 60 && mins % 60 === 0) {
          setIntervalUnit("hours");
          setIntervalValue(mins / 60);
        } else {
          setIntervalUnit("minutes");
          setIntervalValue(mins);
        }
        setIntervalAnchorAt(rule.anchorAt ?? null);
        break;
      }
      case "daily":
        setRecurringTime(`${pad2(rule.hour)}:${pad2(rule.minute)}`);
        setWeekdaysOnly(Boolean(rule.weekdaysOnly));
        break;
      case "weekly":
        setRecurringTime(`${pad2(rule.hour)}:${pad2(rule.minute)}`);
        setWeeklyDays(
          rule.daysOfWeek.length > 0
            ? [...new Set(rule.daysOfWeek)].filter((d) => d >= 1 && d <= 7).sort((a, b) => a - b)
            : [1],
        );
        break;
      case "monthly":
        setRecurringTime(`${pad2(rule.hour)}:${pad2(rule.minute)}`);
        if (rule.dayOfMonth === "last") {
          setMonthlyMode("last");
        } else {
          setMonthlyMode("day");
          setMonthlyDay(Math.min(31, Math.max(1, Math.round(rule.dayOfMonth))));
        }
        break;
      case "cron":
        setCronExpr(rule.expression);
        break;
    }

    setAdvancedOpen(false);
    setSubmitError("");
  };

  createEffect(
    () => `${props.task?.id ?? ""}:${props.task?.updatedAt ?? ""}:${props.initialDateMs ?? ""}`,
    () => {
      hydrateFromProps();
    },
  );

  onSettled(() => {
    queueMicrotask(() => nameInputRef?.focus());
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || busy()) return;
      // 不截断下拉弹窗自身的 Escape 关闭
      if (document.querySelector(".proj-pop, .sel-pop")) return;
      e.preventDefault();
      props.onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  });

  // 目录存在性 & Git 仓库实时校验
  let dirCheckSeq = 0;
  createEffect(
    () => cwd().trim(),
    (dir) => {
      const seq = ++dirCheckSeq;
      if (!dir) {
        setDirState("empty");
        setCwdIsGitRepo(null);
        setBranches([]);
        return;
      }
      setDirState("checking");
      void api
        .directoryExists(dir)
        .then(async (exists) => {
          if (seq !== dirCheckSeq) return;
          setDirState(exists ? "valid" : "invalid");
          if (!exists) {
            setCwdIsGitRepo(false);
            setBranches([]);
            return;
          }
          try {
            const repo = await api.isGitRepo(dir);
            if (seq !== dirCheckSeq) return;
            setCwdIsGitRepo(repo);
            if (repo) {
              const list = await api.listBranches(dir);
              if (seq !== dirCheckSeq) return;
              setBranches(list.branches ?? []);
            } else {
              setBranches([]);
            }
          } catch {
            if (seq !== dirCheckSeq) return;
            setCwdIsGitRepo(null);
            setBranches([]);
          }
        })
        .catch(() => {
          if (seq !== dirCheckSeq) return;
          setDirState("invalid");
          setCwdIsGitRepo(null);
          setBranches([]);
        });
    },
  );

  const everyMinutes = createMemo(() => {
    const raw = Number(intervalValue());
    const safe = Number.isFinite(raw) ? Math.max(1, Math.round(raw)) : 1;
    return intervalUnit() === "hours" ? safe * 60 : safe;
  });

  const builtRule = createMemo<{ rule: ScheduleRule | null; error: string }>(() => {
    const kind = ruleKind();
    switch (kind) {
      case "once": {
        const ms = parseLocalDateTime(onceDate(), onceTime());
        if (ms === null) return { rule: null, error: "请选择有效的日期与时间" };
        return { rule: { kind: "once", runAt: ms }, error: "" };
      }
      case "interval": {
        const mins = everyMinutes();
        if (mins < 1) return { rule: null, error: "间隔时间至少为 1 分钟" };
        return {
          rule: { kind: "interval", everyMinutes: mins, anchorAt: intervalAnchorAt() },
          error: "",
        };
      }
      case "daily": {
        const { hour, minute } = parseHourMinute(recurringTime());
        return {
          rule: { kind: "daily", hour, minute, weekdaysOnly: weekdaysOnly() },
          error: "",
        };
      }
      case "weekly": {
        const days = weeklyDays();
        if (days.length === 0) return { rule: null, error: "请至少选择一个星期" };
        const { hour, minute } = parseHourMinute(recurringTime());
        return {
          rule: { kind: "weekly", daysOfWeek: days, hour, minute },
          error: "",
        };
      }
      case "monthly": {
        const { hour, minute } = parseHourMinute(recurringTime());
        const dom: number | "last" =
          monthlyMode() === "last" ? "last" : Math.min(31, Math.max(1, Math.round(monthlyDay())));
        return {
          rule: { kind: "monthly", dayOfMonth: dom, hour, minute },
          error: "",
        };
      }
      case "cron": {
        const expr = cronExpr().trim();
        if (!expr) return { rule: null, error: "请输入 5 段 Cron 表达式（分 时 日 月 周）" };
        return { rule: { kind: "cron", expression: expr }, error: "" };
      }
    }
  });

  // 防抖 200ms 实时拉取后端接下来 3 次运行时间预览
  let previewSeq = 0;
  createEffect(
    () => {
      const { rule, error } = builtRule();
      return rule ? JSON.stringify(rule) : `err:${error}`;
    },
    () => {
      const { rule, error } = builtRule();
      const seq = ++previewSeq;
      if (!rule) {
        setPreview(null);
        setPreviewLoading(false);
        setPreviewError(error);
        return;
      }
      // 规则变更时立即清空过期预览，避免 200ms 防抖窗口内误用旧校验结果提交非法表达式
      setPreview(null);
      setPreviewError("");
      setPreviewLoading(true);
      const timer = window.setTimeout(() => {
        void schedulePreviewNext(rule, 3)
          .then((res) => {
            if (seq !== previewSeq) return;
            setPreview(res);
            setPreviewError(res.ok ? "" : res.error || "定时规则无效");
            setPreviewLoading(false);
          })
          .catch((err) => {
            if (seq !== previewSeq) return;
            setPreview(null);
            setPreviewError(String(err));
            setPreviewLoading(false);
          });
      }, 200);
      return () => window.clearTimeout(timer);
    },
  );

  const canSubmit = createMemo(() => {
    if (!name().trim() || !cwd().trim() || !prompt().trim()) return false;
    const { rule } = builtRule();
    if (!rule) return false;
    // 已暂停的单次任务允许保存（即使所选时间已过期）
    if (rule.kind === "once" && !enabled()) return true;
    if (previewLoading() || previewError()) return false;
    const p = preview();
    if (rule.kind === "cron" && (!p || !p.ok)) return false;
    if (p && !p.ok) return false;
    return true;
  });

  const advancedSummary = createMemo(() => {
    const parts: string[] = [agentLabel(agentKind()), model().trim() || "默认模型"];
    if (worktree()) parts.push("⎇ Worktree");
    if (misfirePolicy() === "catch_up_once") parts.push("漏跑补跑");
    if (concurrencyPolicy() === "allow_parallel") parts.push("允许并行");
    if (!enabled()) parts.push("创建后暂停");
    return parts.join(" · ");
  });

  const toggleWeekday = (day: number) => {
    setWeeklyDays((prev) => {
      if (prev.includes(day)) {
        return prev.length > 1 ? prev.filter((d) => d !== day) : prev;
      }
      return [...prev, day].sort((a, b) => a - b);
    });
  };

  const browseFolder = async () => {
    const dir = await openDialog({ directory: true, title: "选择目标工作目录" });
    if (typeof dir === "string" && dir) setCwd(dir);
  };

  const buildPayload = (): ScheduleTaskInput | null => {
    const { rule } = builtRule();
    if (!rule) return null;
    const trimmedModel = model().trim();
    const trimmedBase = worktreeBase().trim();
    return {
      name: name().trim(),
      color: color(),
      enabled: enabled(),
      cwd: cwd().trim(),
      prompt: prompt().trim(),
      schedule: rule,
      session: {
        autoMode: false,
        agentKind: agentKind(),
        model: trimmedModel || null,
        mode: "build",
        reasoningEffort: reasoningEffort(),
        worktree: worktree(),
        worktreeBase: worktree() && trimmedBase ? trimmedBase : null,
        ephemeral: ephemeral(),
      },
      misfirePolicy: misfirePolicy(),
      concurrencyPolicy: concurrencyPolicy(),
    };
  };

  const handleSave = async (runAfterSave: boolean) => {
    if (!canSubmit() || busy()) return;
    const payload = buildPayload();
    if (!payload) return;
    setSaving(true);
    setSubmitError("");
    try {
      const saved = isEdit()
        ? await scheduleUpdate(props.task!.id, payload)
        : await scheduleCreate(payload);
      if (runAfterSave) {
        try {
          const run = await scheduleRunNow(saved.id);
          showToast(
            `已保存并启动「${saved.name}」`,
            5000,
            run.threadId
              ? {
                  label: "查看会话 →",
                  onClick: () => {
                    setView("home");
                    void openThread(run.threadId!);
                  },
                }
              : undefined,
          );
        } catch (runErr) {
          showToast(`任务已保存，但立即运行失败：${String(runErr)}`, 5000);
          props.onSaved(saved, false);
          props.onClose();
          return;
        }
      }
      props.onSaved(saved, runAfterSave);
      props.onClose();
    } catch (err) {
      setSubmitError(String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async () => {
    const target = props.task;
    if (!target?.id || busy()) return;
    const ok = await confirm(
      `删除定时任务「${target.name}」？\n\n已启动的历史会话与执行记录会保留，不会删除聊天记录。`,
      { title: "删除定时任务", kind: "warning" },
    );
    if (!ok) return;
    setDeleting(true);
    setSubmitError("");
    try {
      await scheduleDelete(target.id);
      props.onDeleted?.(target.id);
      props.onClose();
    } catch (err) {
      setSubmitError(String(err));
    } finally {
      setDeleting(false);
    }
  };

  return (
    <div
      class="modal-backdrop stm-backdrop"
      onClick={() => {
        if (!busy()) props.onClose();
      }}
    >
      <div
        class="modal stm-modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby="stm-modal-title"
        onClick={(e) => e.stopPropagation()}
      >
        <div class="modal-head">
          <div class="stm-head-title">
            <IconCalendar size={16} class="stm-head-icon" />
            <span id="stm-modal-title">{isEdit() ? "编辑定时任务" : "新建定时任务"}</span>
          </div>
          <button
            type="button"
            class="icon-btn"
            aria-label="关闭"
            disabled={busy()}
            onClick={() => props.onClose()}
          >
            <IconX size={16} />
          </button>
        </div>

        <div class="modal-body stm-body">
          {/* 1. 任务名称 & 颜色标签 */}
          <div class="stm-name-row">
            <div class="field stm-name-field">
              <label class="field-label" for="stm-name">
                任务名称 <span class="stm-req">*</span>
              </label>
              <input
                id="stm-name"
                ref={nameInputRef}
                class="field-input"
                type="text"
                maxlength={80}
                placeholder="例如：每日代码晨检 / 周报汇总"
                value={name()}
                onInput={(e) => setName(e.currentTarget.value)}
              />
            </div>

            <div class="field stm-color-field">
              <span class="field-label">日程色标</span>
              <div class="stm-colors" role="radiogroup" aria-label="任务颜色">
                <For each={SCHEDULE_COLORS}>
                  {(item) => {
                    const selected = () => color() === item.id;
                    return (
                      <button
                        type="button"
                        role="radio"
                        aria-checked={selected() ? "true" : "false"}
                        aria-label={item.label}
                        title={item.label}
                        class={["stm-color-dot", { active: selected() }]}
                        style={{ "--dot-color": swatchCssValue(item.cssVar) }}
                        onClick={() => setColor(item.id)}
                      >
                        <Show when={selected()}>
                          <IconCheck size={11} />
                        </Show>
                      </button>
                    );
                  }}
                </For>
              </div>
            </div>
          </div>

          {/* 2. 目标工作目录 */}
          <div class="field">
            <label class="field-label">
              目标工作目录 <span class="stm-req">*</span>
            </label>
            <div class="stm-dir-row">
              <div class="stm-dir-picker">
                <ProjectPicker
                  value={cwd()}
                  onChange={setCwd}
                  portal
                  allowScratch={false}
                />
              </div>
              <button
                type="button"
                class="btn secondary stm-browse-btn"
                onClick={() => void browseFolder()}
                title="打开系统文件夹选择器"
              >
                <IconFolder size={13} />
                浏览…
              </button>
            </div>
            <Show when={cwd().trim()}>
              <div class={["stm-dir-meta", dirState()]}>
                <span class="stm-dir-path" title={cwd().trim()}>
                  {cwd().trim()}
                </span>
                <Show when={dirState() === "checking"}>
                  <span class="stm-dir-status checking">校验中…</span>
                </Show>
                <Show when={dirState() === "valid"}>
                  <span class="stm-dir-status valid">目录有效</span>
                </Show>
                <Show when={dirState() === "invalid"}>
                  <span class="stm-dir-status invalid" role="alert">
                    目录不存在或无法访问
                  </span>
                </Show>
              </div>
            </Show>
            <Show when={dirState() === "invalid"}>
              <div class="stm-warn-banner" role="alert">
                所选目录当前不存在或无法访问，任务到期触发时将标记为失败，请确认路径或重新选择目录。
              </div>
            </Show>
          </div>

          {/* 3. 启动提示词 */}
          <div class="field">
            <label class="field-label" for="stm-prompt">
              启动提示词 <span class="stm-req">*</span>
            </label>
            <textarea
              id="stm-prompt"
              class="field-input stm-prompt"
              rows={4}
              placeholder={"到点后将在上述目录中自动启动新会话并发送此提示词。\n例如：检查 git status、昨日提交记录与未解决 TODO，生成简明的今日巡检摘要。"}
              value={prompt()}
              onInput={(e) => setPrompt(e.currentTarget.value)}
            />
          </div>

          {/* 4. 定时规则 */}
          <div class="field">
            <span class="field-label">执行计划</span>
            <div class="theme-seg stm-rule-seg" role="tablist" aria-label="定时频率类型">
              <For each={RULE_TABS}>
                {(tab) => (
                  <button
                    type="button"
                    role="tab"
                    aria-selected={ruleKind() === tab.kind ? "true" : "false"}
                    class={["theme-seg-btn stm-rule-tab", { active: ruleKind() === tab.kind }]}
                    onClick={() => setRuleKind(tab.kind)}
                  >
                    {tab.label}
                  </button>
                )}
              </For>
            </div>

            <div class="stm-rule-panel">
              <Show when={ruleKind() === "once"}>
                <div class="stm-inline-grid">
                  <label class="stm-sub-field">
                    <span>执行日期</span>
                    <input
                      type="date"
                      class="field-input stm-mono"
                      value={onceDate()}
                      onInput={(e) => setOnceDate(e.currentTarget.value)}
                    />
                  </label>
                  <label class="stm-sub-field">
                    <span>执行时间</span>
                    <input
                      type="time"
                      class="field-input stm-mono"
                      value={onceTime()}
                      onInput={(e) => setOnceTime(e.currentTarget.value)}
                    />
                  </label>
                </div>
                <div class="field-hint">单次任务在触发或过期后将自动关闭，不会重复执行。</div>
              </Show>

              <Show when={ruleKind() === "interval"}>
                <div class="stm-interval-row">
                  <span class="stm-inline-label">每隔</span>
                  <input
                    type="number"
                    min={1}
                    max={intervalUnit() === "hours" ? 720 : 10080}
                    class="field-input stm-mono stm-num-input"
                    aria-label="间隔数值"
                    value={intervalValue()}
                    onInput={(e) => {
                      const v = Number.parseInt(e.currentTarget.value, 10);
                      setIntervalValue(Number.isFinite(v) && v >= 1 ? v : 1);
                    }}
                  />
                  <div class="theme-seg stm-unit-seg">
                    <button
                      type="button"
                      class={["theme-seg-btn", { active: intervalUnit() === "minutes" }]}
                      onClick={() => setIntervalUnit("minutes")}
                    >
                      分钟
                    </button>
                    <button
                      type="button"
                      class={["theme-seg-btn", { active: intervalUnit() === "hours" }]}
                      onClick={() => setIntervalUnit("hours")}
                    >
                      小时
                    </button>
                  </div>
                  <span class="stm-inline-label">运行一次</span>
                </div>
                <Show when={everyMinutes() < 15}>
                  <div class="stm-warn-inline">
                    当前间隔为 {everyMinutes()} 分钟，高频触发会持续创建会话并消耗模型配额，请确认需要此频率。
                  </div>
                </Show>
              </Show>

              <Show when={ruleKind() === "daily"}>
                <div class="stm-daily-row">
                  <label class="stm-sub-field stm-time-box">
                    <span>触发时间</span>
                    <input
                      type="time"
                      class="field-input stm-mono"
                      value={recurringTime()}
                      onInput={(e) => setRecurringTime(e.currentTarget.value)}
                    />
                  </label>
                  <label class="stm-check-inline">
                    <input
                      type="checkbox"
                      checked={weekdaysOnly()}
                      onChange={(e) => setWeekdaysOnly(e.currentTarget.checked)}
                    />
                    <span>仅工作日（周一至周五）</span>
                  </label>
                </div>
              </Show>

              <Show when={ruleKind() === "weekly"}>
                <div class="stm-weekly-wrap">
                  <div class="stm-weekdays-head">
                    <span class="stm-sub-label">重复星期</span>
                    <div class="stm-quick-links">
                      <button type="button" onClick={() => setWeeklyDays([1, 2, 3, 4, 5])}>工作日</button>
                      <button type="button" onClick={() => setWeeklyDays([1, 2, 3, 4, 5, 6, 7])}>每天</button>
                      <button type="button" onClick={() => setWeeklyDays([6, 7])}>周末</button>
                    </div>
                  </div>
                  <div class="stm-weekdays" role="group" aria-label="选择星期">
                    <For each={WEEKDAY_SHORT}>
                      {(label, index) => {
                        const day = index() + 1;
                        const active = () => weeklyDays().includes(day);
                        return (
                          <button
                            type="button"
                            aria-pressed={active() ? "true" : "false"}
                            class={["stm-day-pill", { active: active() }]}
                            onClick={() => toggleWeekday(day)}
                          >
                            周{label}
                          </button>
                        );
                      }}
                    </For>
                  </div>
                  <label class="stm-sub-field stm-time-box">
                    <span>触发时间</span>
                    <input
                      type="time"
                      class="field-input stm-mono"
                      value={recurringTime()}
                      onInput={(e) => setRecurringTime(e.currentTarget.value)}
                    />
                  </label>
                </div>
              </Show>

              <Show when={ruleKind() === "monthly"}>
                <div class="stm-monthly-wrap">
                  <div class="stm-monthly-row">
                    <div class="theme-seg stm-monthly-mode">
                      <button
                        type="button"
                        class={["theme-seg-btn", { active: monthlyMode() === "day" }]}
                        onClick={() => setMonthlyMode("day")}
                      >
                        指定日期
                      </button>
                      <button
                        type="button"
                        class={["theme-seg-btn", { active: monthlyMode() === "last" }]}
                        onClick={() => setMonthlyMode("last")}
                      >
                        每月最后一天
                      </button>
                    </div>
                    <Show when={monthlyMode() === "day"}>
                      <label class="stm-month-day-pick">
                        <span>每月</span>
                        <select
                          class="field-input stm-mono stm-day-select"
                          value={monthlyDay()}
                          onChange={(e) => setMonthlyDay(Number(e.currentTarget.value) || 1)}
                        >
                          <For each={MONTH_DAYS}>
                            {(d) => <option value={d}>{d} 日</option>}
                          </For>
                        </select>
                      </label>
                    </Show>
                    <label class="stm-sub-field stm-time-box">
                      <span>触发时间</span>
                      <input
                        type="time"
                        class="field-input stm-mono"
                        value={recurringTime()}
                        onInput={(e) => setRecurringTime(e.currentTarget.value)}
                      />
                    </label>
                  </div>
                  <Show when={monthlyMode() === "day" && monthlyDay() > 28}>
                    <div class="field-hint">遇到不足 {monthlyDay()} 天的月份（如 2 月），自动落在当月最后一天执行。</div>
                  </Show>
                </div>
              </Show>

              <Show when={ruleKind() === "cron"}>
                <div class="stm-cron-wrap">
                  <input
                    type="text"
                    class="field-input stm-mono"
                    placeholder="分 时 日 月 周，例如 0 9 * * 1-5"
                    aria-label="5 段 Cron 表达式"
                    value={cronExpr()}
                    onInput={(e) => setCronExpr(e.currentTarget.value)}
                  />
                  <div class="stm-cron-presets">
                    <For each={CRON_PRESETS}>
                      {(preset) => (
                        <button
                          type="button"
                          class={["stm-chip-btn", { active: cronExpr().trim() === preset.expr }]}
                          onClick={() => setCronExpr(preset.expr)}
                        >
                          <span>{preset.label}</span>
                          <code>{preset.expr}</code>
                        </button>
                      )}
                    </For>
                  </div>
                  <div class="field-hint">
                    标准 5 段 Cron：<code>分(0-59) 时(0-23) 日(1-31) 月(1-12) 周(0-7，0/7 为周日)</code>，支持 <code>*</code>、<code>*/n</code>、<code>a-b</code>、逗号列表。
                  </div>
                </div>
              </Show>

              {/* 实时下 3 次触发时间预览条 */}
              <div class={["stm-preview", { error: Boolean(previewError()) }]}>
                <div class="stm-preview-head">
                  <span class="stm-preview-summary">
                    <Show
                      when={!previewError()}
                      fallback={<span class="stm-preview-err">{previewError()}</span>}
                    >
                      {preview()?.humanText ||
                        (builtRule().rule ? formatScheduleRuleSummary(builtRule().rule!) : "请完善执行计划")}
                    </Show>
                  </span>
                  <span class="stm-tz-tag" title="定时规则按本机系统时区计算">
                    {localTz}
                  </span>
                </div>
                <Show when={!previewError()}>
                  <div class="stm-preview-times">
                    <Show
                      when={!previewLoading()}
                      fallback={<span class="stm-preview-muted">正在计算接下来 3 次运行时间…</span>}
                    >
                      <Show
                        when={(preview()?.nextRuns.length ?? 0) > 0}
                        fallback={
                          <span class="stm-preview-muted">
                            {ruleKind() === "once" ? "所选时间已过期，将不会自动触发" : "暂无可计算的未来触发时间"}
                          </span>
                        }
                      >
                        <span class="stm-preview-label">后续运行</span>
                        <For each={preview()!.nextRuns.slice(0, 3)}>
                          {(ts) => (
                            <span class="stm-run-chip" title={formatFullDateTime(ts)}>
                              {formatFriendlyRunTime(ts)}
                            </span>
                          )}
                        </For>
                      </Show>
                    </Show>
                  </div>
                </Show>
              </div>
            </div>
          </div>

          {/* 5. 可折叠「高级会话选项」 */}
          <div class="stm-advanced">
            <button
              type="button"
              class="stm-advanced-toggle"
              aria-expanded={advancedOpen() ? "true" : "false"}
              onClick={() => setAdvancedOpen((v) => !v)}
            >
              <IconChevron size={13} open={advancedOpen()} />
              <span class="stm-advanced-title">高级会话选项</span>
              <span class="stm-advanced-summary" title={advancedSummary()}>
                {advancedSummary()}
              </span>
            </button>

            <Show when={advancedOpen()}>
              <div class="stm-advanced-body">
                {/* 模型 */}
                <div class="field">
                  <span class="field-label">模型</span>
                  <ModelPicker
                    agentKind={agentKind()}
                    agentKinds={availableAgentKinds()}
                    model={model()}
                    onPickModel={(kind, nextModel) => {
                      if (kind === "lyra" || kind === "antigravity") {
                        setAgentKind(kind);
                        setModel(nextModel);
                        setReasoningEffort(null);
                      }
                    }}
                    allowDefault
                    defaultLabel="默认模型"
                    portal
                    favorites
                  />
                </div>

                {/* Git Worktree 隔离 */}
                <div class="field">
                  <label class="setting-check stm-check-row">
                    <input
                      type="checkbox"
                      checked={worktree()}
                      onChange={(e) => setWorktree(e.currentTarget.checked)}
                    />
                    <div>
                      <span class="field-label">在独立 Git Worktree 中运行</span>
                      <span class="field-hint">
                        自动新建独立分支（<code>sched/…</code>）与工作目录，避免定时代码任务干扰主工作区未提交的修改。
                      </span>
                    </div>
                  </label>
                  <Show when={worktree()}>
                    <div class="stm-worktree-base">
                      <label class="stm-sub-field">
                        <span>基于分支（可选）</span>
                        <input
                          type="text"
                          class="field-input stm-mono"
                          list="stm-branch-list"
                          placeholder="留空则基于仓库当前 HEAD"
                          value={worktreeBase()}
                          onInput={(e) => setWorktreeBase(e.currentTarget.value)}
                        />
                        <datalist id="stm-branch-list">
                          <For each={branches()}>
                            {(branch) => <option value={branch} />}
                          </For>
                        </datalist>
                      </label>
                      <Show when={cwdIsGitRepo() === false}>
                        <div class="stm-warn-inline">
                          当前目标目录不是 Git 仓库，开启 Worktree 可能导致启动失败。
                        </div>
                      </Show>
                    </div>
                  </Show>
                </div>

                {/* 漏跑与并发策略 */}
                <div class="stm-policy-grid">
                  <div class="field">
                    <span class="field-label">漏跑策略（调度迟到超过 60 秒）</span>
                    <div class="theme-seg">
                      <button
                        type="button"
                        class={["theme-seg-btn", { active: misfirePolicy() === "skip" }]}
                        onClick={() => setMisfirePolicy("skip")}
                      >
                        跳过漏跑
                      </button>
                      <button
                        type="button"
                        class={["theme-seg-btn", { active: misfirePolicy() === "catch_up_once" }]}
                        onClick={() => setMisfirePolicy("catch_up_once")}
                      >
                        发现漏跑时补跑一次（24h 内）
                      </button>
                    </div>
                  </div>

                  <div class="field">
                    <span class="field-label">并发策略（上次任务仍在运行）</span>
                    <div class="theme-seg">
                      <button
                        type="button"
                        class={["theme-seg-btn", { active: concurrencyPolicy() === "skip" }]}
                        onClick={() => setConcurrencyPolicy("skip")}
                      >
                        上次未结束则跳过
                      </button>
                      <button
                        type="button"
                        class={["theme-seg-btn", { active: concurrencyPolicy() === "allow_parallel" }]}
                        onClick={() => setConcurrencyPolicy("allow_parallel")}
                      >
                        允许并行启动
                      </button>
                    </div>
                  </div>
                </div>

                {/* 临时会话 & 启用状态 */}
                <div class="stm-flags-row">
                  <label class="stm-check-inline">
                    <input
                      type="checkbox"
                      checked={enabled()}
                      onChange={(e) => setEnabled(e.currentTarget.checked)}
                    />
                    <span>{isEdit() ? "启用此定时任务" : "创建后立即启用"}</span>
                  </label>
                  <label class="stm-check-inline">
                    <input
                      type="checkbox"
                      checked={ephemeral()}
                      onChange={(e) => setEphemeral(e.currentTarget.checked)}
                    />
                    <span>临时会话（退出应用时自动删除）</span>
                  </label>
                </div>
              </div>
            </Show>
          </div>

          <Show when={submitError()}>
            <div class="stm-submit-error" role="alert">
              {submitError()}
            </div>
          </Show>
        </div>

        <div class="modal-foot stm-foot">
          <div class="stm-foot-left">
            <Show when={isEdit()}>
              <button
                type="button"
                class="btn danger stm-icon-text-btn"
                disabled={busy()}
                onClick={() => void handleDelete()}
              >
                <IconTrash size={14} />
                {deleting() ? "删除中…" : "删除"}
              </button>
            </Show>
          </div>
          <div class="stm-foot-right">
            <button
              type="button"
              class="btn secondary"
              disabled={busy()}
              onClick={() => props.onClose()}
            >
              取消
            </button>
            <button
              type="button"
              class="btn secondary stm-icon-text-btn"
              disabled={!canSubmit() || busy()}
              onClick={() => void handleSave(true)}
              title="保存配置并立即在目标目录启动一次会话"
            >
              <IconPlay size={13} />
              保存并立即运行
            </button>
            <button
              type="button"
              class="btn primary"
              disabled={!canSubmit() || busy()}
              onClick={() => void handleSave(false)}
            >
              {saving() ? "保存中…" : isEdit() ? "保存更改" : "创建任务"}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}

export function ScheduleTaskModal(props: ScheduleTaskModalProps) {
  return (
    <Show when={props.open}>
      <ScheduleTaskModalContent
        task={props.task}
        initialDateMs={props.initialDateMs}
        onClose={props.onClose}
        onSaved={props.onSaved}
        onDeleted={props.onDeleted}
      />
    </Show>
  );
}

export default ScheduleTaskModal;
