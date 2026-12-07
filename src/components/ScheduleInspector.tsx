import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import { api } from "../ipc";
import { showToast } from "../store";
import {
  colorCssVar,
  dirBasename,
  formatDuration,
  formatFriendlyRunTime,
  formatMonthDayTime,
  formatRelativeCountdown,
  formatScheduleRuleSummary,
  RUN_STATUS_META,
  RUN_TRIGGER_LABEL,
  schedulePreviewNext,
  type SchedulePreviewResult,
  type ScheduleRunRecord,
  type ScheduledTask,
} from "../schedule";
import {
  IconAntigravity,
  IconCheck,
  IconCopy,
  IconFolder,
  IconLyra,
  IconPencil,
  IconPlay,
  IconRefresh,
  IconRepeat,
  IconStopwatch,
  IconTrash,
  IconX,
} from "./icons";

export interface ScheduleInspectorProps {
  task: ScheduledTask;
  focusedAt?: number | null;
  runs: ScheduleRunRecord[];
  runsLoading: boolean;
  runningNow: boolean;
  nowMs: number;
  onClose: () => void;
  onToggle: (task: ScheduledTask, enabled: boolean) => void;
  onRunNow: (task: ScheduledTask) => void;
  onEdit: (task: ScheduledTask) => void;
  onDelete: (task: ScheduledTask) => void;
  onOpenThread: (threadId: string) => void;
  onRefreshRuns: () => void;
}

export function ScheduleInspector(props: ScheduleInspectorProps) {
  const [preview, setPreview] = createSignal<SchedulePreviewResult | null>(null);
  const [promptExpanded, setPromptExpanded] = createSignal(false);
  const [copiedPrompt, setCopiedPrompt] = createSignal(false);
  const [expandedErrors, setExpandedErrors] = createSignal<Record<string, boolean>>({});
  let previewTicket = 0;

  createEffect(
    () => `${props.task.id}:${JSON.stringify(props.task.schedule)}`,
    () => {
      const ticket = ++previewTicket;
      const rule = props.task.schedule;
      setPromptExpanded(false);
      void schedulePreviewNext(rule, 3).then(
        (res) => {
          if (ticket === previewTicket) setPreview(res);
        },
        () => {
          if (ticket === previewTicket) setPreview(null);
        },
      );
    },
  );

  const isLongPrompt = createMemo(() => {
    const text = props.task.prompt;
    return text.length > 160 || text.split("\n").length > 4;
  });

  const copyPrompt = async () => {
    try {
      await navigator.clipboard.writeText(props.task.prompt);
      setCopiedPrompt(true);
      showToast("已复制提示词");
      window.setTimeout(() => setCopiedPrompt(false), 1500);
    } catch {
      showToast("复制失败，请手动选中复制");
    }
  };

  const revealDirectory = () => {
    if (!props.task.cwd) return;
    void api.openInExplorer(props.task.cwd).catch((err) => {
      showToast(`打开目录失败：${String(err)}`);
    });
  };

  const sessionSummary = createMemo(() => {
    const s = props.task.session;
    const backendLabel = s.agentKind === "antigravity" ? "Antigravity" : "Lyra";
    const modelLabel = s.model?.trim() || "默认模型";
    const effort = s.reasoningEffort?.trim() ? ` · ${s.reasoningEffort.trim()}` : "";
    return {
      kind: s.agentKind,
      label: `${backendLabel} · ${modelLabel}${effort}`,
    };
  });

  const toggleErrorExpand = (id: string) => {
    setExpandedErrors((prev) => ({ ...prev, [id]: !prev[id] }));
  };

  const misfireLabel = () =>
    props.task.misfirePolicy === "catch_up_once" ? "24h 内补跑一次" : "漏跑跳过";
  const concurrencyLabel = () =>
    props.task.concurrencyPolicy === "allow_parallel" ? "允许并行" : "并发跳过";

  return (
    <aside
      class="sched-inspector"
      aria-label={`任务详情：${props.task.name}`}
      style={{ "--task-color": colorCssVar(props.task.color) }}
    >
      <div class="sched-inspector-head">
        <div class="sched-inspector-title-row">
          <span class="sched-color-dot lg" aria-hidden="true" />
          <div class="sched-inspector-title-wrap">
            <h2 class="sched-inspector-title" title={props.task.name}>
              {props.task.name}
            </h2>
            <div class="sched-inspector-state-row">
              <span class={["sched-state-pill", props.task.enabled ? "on" : "off"]}>
                {props.task.enabled ? "已启用" : "已暂停"}
              </span>
              <Show when={props.task.enabled && props.task.nextRunAt}>
                {(nextAt) => (
                  <span class="sched-inspector-countdown">
                    {formatRelativeCountdown(nextAt(), props.nowMs)}
                  </span>
                )}
              </Show>
            </div>
          </div>
          <button
            type="button"
            class="icon-btn sched-inspector-close"
            title="关闭详情"
            aria-label="关闭详情"
            onClick={props.onClose}
          >
            <IconX size={16} />
          </button>
        </div>

        <div class="sched-inspector-actions">
          <button
            type="button"
            class="btn primary sched-run-now-btn"
            disabled={props.runningNow}
            onClick={() => props.onRunNow(props.task)}
            title="立即在目标目录启动一次会话"
          >
            <Show when={props.runningNow} fallback={<IconPlay size={13} />}>
              <span class="spinner small" />
            </Show>
            <span>{props.runningNow ? "启动中…" : "立即运行"}</span>
          </button>

          <label
            class="sched-switch-wrap"
            title={props.task.enabled ? "点击暂停该定时任务" : "点击启用该定时任务"}
          >
            <input
              type="checkbox"
              role="switch"
              class="sched-switch-input"
              checked={props.task.enabled}
              aria-label={props.task.enabled ? "暂停任务" : "启用任务"}
              onChange={(e) => props.onToggle(props.task, e.currentTarget.checked)}
            />
            <span class="sched-switch-track" aria-hidden="true">
              <span class="sched-switch-thumb" />
            </span>
          </label>

          <button
            type="button"
            class="icon-btn"
            title="编辑任务"
            aria-label="编辑任务"
            onClick={() => props.onEdit(props.task)}
          >
            <IconPencil size={15} />
          </button>
          <button
            type="button"
            class="icon-btn sched-danger-icon"
            title="删除任务"
            aria-label="删除任务"
            onClick={() => props.onDelete(props.task)}
          >
            <IconTrash size={15} />
          </button>
        </div>
      </div>

      <div class="sched-inspector-body">
        <Show when={props.focusedAt}>
          {(at) => (
            <div class="sched-focused-banner">
              <IconStopwatch size={13} />
              <span>已选排期：{formatFriendlyRunTime(at(), props.nowMs)}</span>
            </div>
          )}
        </Show>

        <Show when={!props.task.dirValid}>
          <div class="sched-dir-alert" role="alert">
            <strong>目标目录不可用</strong>
            <p>
              目录「{props.task.cwd || "未设置"}」当前不存在或无法访问，按时触发将会失败。请点击上方编辑按钮更新工作目录。
            </p>
          </div>
        </Show>

        <section class="sched-section">
          <div class="sched-section-label">目标目录</div>
          <button
            type="button"
            class={["sched-dir-card", { invalid: !props.task.dirValid }]}
            onClick={revealDirectory}
            title={`在资源管理器中打开：${props.task.cwd}`}
          >
            <IconFolder size={14} />
            <div class="sched-dir-card-text">
              <span class="sched-dir-name">{dirBasename(props.task.cwd)}</span>
              <span class="sched-dir-path">{props.task.cwd}</span>
            </div>
          </button>
        </section>

        <section class="sched-section">
          <div class="sched-section-label">执行计划</div>
          <div class="sched-rule-box">
            <div class="sched-rule-main">
              <Show when={props.task.schedule.kind !== "once"}>
                <IconRepeat size={13} />
              </Show>
              <span>{preview()?.humanText || formatScheduleRuleSummary(props.task.schedule)}</span>
            </div>
            <Show when={props.task.schedule.kind === "cron"}>
              <code class="sched-cron-chip">
                {props.task.schedule.kind === "cron" ? props.task.schedule.expression : ""}
              </code>
            </Show>
            <Show when={props.task.enabled && (preview()?.nextRuns?.length ?? 0) > 0}>
              <div class="sched-next-runs">
                <span class="sched-next-runs-label">接下来 3 次</span>
                <div class="sched-next-runs-list">
                  <For each={preview()!.nextRuns.slice(0, 3)}>
                    {(ts) => (
                      <span class="sched-next-run-pill" title={formatMonthDayTime(ts)}>
                        {formatFriendlyRunTime(ts, props.nowMs)}
                      </span>
                    )}
                  </For>
                </div>
              </div>
            </Show>
            <Show when={!props.task.enabled}>
              <div class="sched-rule-muted">任务已暂停，启用后将按计划自动调度</div>
            </Show>
          </div>
        </section>

        <section class="sched-section">
          <div class="sched-section-label">会话配置</div>
          <div class="sched-meta-chips">
            <span class="sched-meta-chip primary">
              <Show when={sessionSummary().kind === "lyra"}>
                <IconLyra size={12} />
              </Show>
              <Show when={sessionSummary().kind === "antigravity"}>
                <IconAntigravity size={12} />
              </Show>
              <span>{sessionSummary().label}</span>
            </span>
            <Show when={props.task.session.worktree}>
              <span
                class="sched-meta-chip worktree"
                title={
                  props.task.session.worktreeBase
                    ? `独立 Git Worktree（基于 ${props.task.session.worktreeBase}）`
                    : "独立 Git Worktree"
                }
              >
                ⎇ Worktree
                <Show when={props.task.session.worktreeBase}>
                  {` · ${props.task.session.worktreeBase}`}
                </Show>
              </span>
            </Show>
            <Show when={props.task.session.ephemeral}>
              <span class="sched-meta-chip">临时会话</span>
            </Show>
            <span class="sched-meta-chip">{misfireLabel()}</span>
            <span class="sched-meta-chip">{concurrencyLabel()}</span>
          </div>
        </section>

        <section class="sched-section">
          <div class="sched-section-head">
            <span class="sched-section-label">启动提示词</span>
            <button
              type="button"
              class="sched-link-btn"
              onClick={() => void copyPrompt()}
              title="复制提示词"
            >
              <Show when={copiedPrompt()} fallback={<IconCopy size={12} />}>
                <IconCheck size={12} />
              </Show>
              <span>{copiedPrompt() ? "已复制" : "复制"}</span>
            </button>
          </div>
          <div class={["sched-prompt-box", { clamped: isLongPrompt() && !promptExpanded() }]}>
            {props.task.prompt}
          </div>
          <Show when={isLongPrompt()}>
            <button
              type="button"
              class="sched-link-btn sched-prompt-more"
              onClick={() => setPromptExpanded((v) => !v)}
            >
              {promptExpanded() ? "收起提示词" : "展开全部提示词"}
            </button>
          </Show>
        </section>

        <section class="sched-section sched-history-section">
          <div class="sched-section-head">
            <span class="sched-section-label">
              执行历史
              <Show when={props.runs.length > 0}>
                <em class="sched-count-em">{props.runs.length}</em>
              </Show>
            </span>
            <button
              type="button"
              class="icon-btn sched-mini-refresh"
              title="刷新执行历史"
              aria-label="刷新执行历史"
              disabled={props.runsLoading}
              onClick={props.onRefreshRuns}
            >
              <IconRefresh size={13} />
            </button>
          </div>

          <Show
            when={props.runs.length > 0}
            fallback={
              <div class="sched-history-empty">
                <span>{props.runsLoading ? "正在读取执行记录…" : "暂无执行记录"}</span>
                <Show when={!props.runsLoading}>
                  <small>点击上方「立即运行」可立刻在目标目录验证任务</small>
                </Show>
              </div>
            }
          >
            <ol class="sched-run-timeline">
              <For each={props.runs}>
                {(run) => {
                  const meta = () => RUN_STATUS_META[run.status];
                  const detailText = () => run.error || run.skipReason || "";
                  const isDetailExpanded = () => !!expandedErrors()[run.id];
                  return (
                    <li class={["sched-run-item", `tone-${meta().tone}`]}>
                      <span class="sched-run-dot" aria-hidden="true" />
                      <div class="sched-run-card">
                        <div class="sched-run-top">
                          <span class="sched-run-time">{formatMonthDayTime(run.startedAt)}</span>
                          <span class="sched-run-trigger">{RUN_TRIGGER_LABEL[run.trigger]}</span>
                          <span class={["sched-status-badge", `tone-${meta().tone}`]}>
                            <Show when={meta().tone === "running"}>
                              <span class="spinner small" />
                            </Show>
                            {meta().label}
                          </span>
                          <span class="sched-run-dur">
                            {formatDuration(run.startedAt, run.finishedAt, props.nowMs)}
                          </span>
                        </div>

                        <Show when={detailText()}>
                          <div
                            class={["sched-run-note", { expanded: isDetailExpanded() }]}
                            onClick={() => toggleErrorExpand(run.id)}
                            title="点击展开/收起详情"
                          >
                            {detailText()}
                          </div>
                        </Show>

                        <Show when={run.threadId}>
                          {(threadId) => (
                            <div class="sched-run-foot">
                              <button
                                type="button"
                                class="sched-open-thread-btn"
                                onClick={() => props.onOpenThread(threadId())}
                              >
                                打开会话 →
                              </button>
                            </div>
                          )}
                        </Show>
                      </div>
                    </li>
                  );
                }}
              </For>
            </ol>
          </Show>
        </section>
      </div>
    </aside>
  );
}

export default ScheduleInspector;
