import { useMobileDismiss } from "../starlink/mobileHistory";
import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { Portal } from "@solidjs/web";
import {
  formatQuotaResetCountdown,
  formatQuotaUpdatedAgo,
  pickQuotaBuckets,
  quotaTone,
  shortQuotaGroupName,
} from "../antigravityQuota";
import {
  codexQuotaErrorFor,
  codexQuotaLoadingFor,
  codexQuotaSnapshotFor,
  ensureCodexQuota,
  refreshCodexQuota,
  state,
} from "../store";
import { IconRefresh } from "./icons";

const CLOCK_TICK_MS = 30_000;
const BG_REFRESH_MS = 180_000;

/**
 * Codex CLI 紧凑配额胶囊与详情浮层（展示当前账号的 5h 与周剩余用量，样式与反重力一致）。
 */
export function CodexQuotaBadge(props: {
  accountId?: string | null;
  class?: string;
}) {
  const [opened, setOpened] = createSignal(false);
  useMobileDismiss(opened, () => setOpened(false));
  const [nowMs, setNowMs] = createSignal(Date.now());
  const [coords, setCoords] = createSignal<{ left: number; top?: number; bottom?: number }>({
    left: 12,
    bottom: 60,
  });

  let triggerRef: HTMLButtonElement | undefined;
  let panelRef: HTMLDivElement | undefined;

  const targetAccountId = () => props.accountId?.trim() || undefined;
  const accountLabel = createMemo(() => {
    const id = targetAccountId();
    if (!id) return undefined;
    const acc = state.codexAccounts?.accounts.find((a) => a.id === id);
    return acc?.label?.trim() || acc?.email?.trim() || undefined;
  });
  const snapshot = () => codexQuotaSnapshotFor(targetAccountId());
  const loading = () => codexQuotaLoadingFor(targetAccountId());
  const errorMsg = () => codexQuotaErrorFor(targetAccountId());

  // 挂载或切换账号时懒拉取一次配额（60s 内走缓存）。
  createEffect(
    () => targetAccountId() ?? state.codexAccounts?.activeAccountId ?? null,
    () => {
      void ensureCodexQuota(targetAccountId());
    },
  );

  // 定时刷新倒计时显示与后台静默同步（仅页面可见时刷新）。
  const clockTimer = window.setInterval(() => setNowMs(Date.now()), CLOCK_TICK_MS);
  const bgTimer = window.setInterval(() => {
    if (document.visibilityState === "visible") {
      void refreshCodexQuota(false, targetAccountId());
    }
  }, BG_REFRESH_MS);
  onCleanup(() => {
    window.clearInterval(clockTimer);
    window.clearInterval(bgTimer);
  });

  const activeGroup = createMemo(() => snapshot()?.groups?.[0] ?? null);
  const activeBuckets = createMemo(() => pickQuotaBuckets(activeGroup()));

  const worstTone = createMemo<"ok" | "warn" | "low">(() => {
    const { fiveHour, weekly } = activeBuckets();
    const values = [fiveHour?.remainingPercent, weekly?.remainingPercent].filter(
      (v): v is number => typeof v === "number",
    );
    if (values.length === 0) return "ok";
    return quotaTone(Math.min(...values));
  });

  const fiveHourDisplay = createMemo(() => {
    const b = activeBuckets().fiveHour;
    if (!b) return null;
    return {
      percent: b.remainingPercent,
      tone: quotaTone(b.remainingPercent),
    };
  });

  const weeklyDisplay = createMemo(() => {
    const b = activeBuckets().weekly;
    if (!b) return null;
    return {
      percent: b.remainingPercent,
      tone: quotaTone(b.remainingPercent),
    };
  });

  const triggerTitle = createMemo(() => {
    const label = accountLabel();
    const prefix = label ? `Codex（${label}）` : "Codex";
    const group = activeGroup();
    if (!group) {
      if (loading()) return `正在查询 ${prefix} 用量…`;
      if (errorMsg()) return `${prefix} 用量获取失败：${errorMsg()}\n点击重试或查看详情`;
      return `${prefix} 用量：点击查询剩余额度`;
    }
    const { fiveHour, weekly } = activeBuckets();
    const plan = snapshot()?.planType?.trim();
    const lines = [plan ? `${prefix} · ${plan}` : prefix];
    if (fiveHour) {
      const cd = formatQuotaResetCountdown(fiveHour.resetTime, nowMs());
      lines.push(`5h 剩余 ${fiveHour.remainingPercent}%${cd ? `（${cd}后重置）` : ""}`);
    }
    if (weekly) {
      const cd = formatQuotaResetCountdown(weekly.resetTime, nowMs());
      lines.push(`周剩余 ${weekly.remainingPercent}%${cd ? `（${cd}后重置）` : ""}`);
    }
    lines.push("点击查看详情或刷新");
    return lines.join("\n");
  });

  const updateCoords = () => {
    const rect = triggerRef?.getBoundingClientRect();
    if (!rect) return;
    const panelWidth = 268;
    const margin = 10;
    const left = Math.max(margin, Math.min(rect.left, window.innerWidth - panelWidth - margin));
    const spaceAbove = rect.top;
    if (spaceAbove >= 220) {
      setCoords({ left, bottom: window.innerHeight - rect.top + 8 });
    } else {
      setCoords({ left, top: rect.bottom + 8 });
    }
  };

  createEffect(opened, (isOpen) => {
    if (!isOpen) return;
    setNowMs(Date.now());
    updateCoords();
    const onPointerDown = (event: MouseEvent) => {
      const target = event.target as Node | null;
      if (target && (triggerRef?.contains(target) || panelRef?.contains(target))) {
        return;
      }
      setOpened(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        setOpened(false);
      }
    };
    const onResize = () => updateCoords();
    window.addEventListener("mousedown", onPointerDown, true);
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("resize", onResize);
    return () => {
      window.removeEventListener("mousedown", onPointerDown, true);
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("resize", onResize);
    };
  });

  const toggleOpen = () => {
    const next = !opened();
    setOpened(next);
    if (next && !snapshot() && !loading()) {
      void refreshCodexQuota(true, targetAccountId());
    }
  };

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        class={[
          "pill",
          "agy-quota-pill",
          props.class,
          {
            active: opened(),
            loading: loading(),
            warn: worstTone() === "warn",
            low: worstTone() === "low",
          },
        ]}
        title={triggerTitle()}
        aria-haspopup="dialog"
        aria-expanded={opened() ? "true" : "false"}
        onClick={toggleOpen}
      >
        <Show
          when={fiveHourDisplay() || weeklyDisplay()}
          fallback={
            <Show
              when={loading()}
              fallback={<span class="agy-quota-placeholder">用量—</span>}
            >
              <span class="agy-quota-cell">
                <span class="agy-quota-tag">5h</span>
                <span class="agy-quota-val muted">—</span>
              </span>
              <span class="agy-quota-sep" aria-hidden="true" />
              <span class="agy-quota-cell">
                <span class="agy-quota-tag">周</span>
                <span class="agy-quota-val muted">—</span>
              </span>
            </Show>
          }
        >
          <Show when={fiveHourDisplay()}>
            {(item) => (
              <span class="agy-quota-cell">
                <span class="agy-quota-tag">5h</span>
                <span class={`agy-quota-val ${item().tone}`}>
                  {item().percent}<span class="agy-quota-unit">%</span>
                </span>
                <span class="agy-quota-bar" aria-hidden="true">
                  <span
                    class={`agy-quota-fill ${item().tone}`}
                    style={{ width: `${item().percent}%` }}
                  />
                </span>
              </span>
            )}
          </Show>
          <Show when={fiveHourDisplay() && weeklyDisplay()}>
            <span class="agy-quota-sep" aria-hidden="true" />
          </Show>
          <Show when={weeklyDisplay()}>
            {(item) => (
              <span class="agy-quota-cell">
                <span class="agy-quota-tag">周</span>
                <span class={`agy-quota-val ${item().tone}`}>
                  {item().percent}<span class="agy-quota-unit">%</span>
                </span>
                <span class="agy-quota-bar" aria-hidden="true">
                  <span
                    class={`agy-quota-fill ${item().tone}`}
                    style={{ width: `${item().percent}%` }}
                  />
                </span>
              </span>
            )}
          </Show>
        </Show>
      </button>

      <Show when={opened()}>
        <Portal>
          <div
            ref={panelRef}
            class="agy-quota-popover"
            role="dialog"
            aria-label="Codex 用量详情"
            style={{
              left: `${coords().left}px`,
              ...(coords().top !== undefined ? { top: `${coords().top}px` } : {}),
              ...(coords().bottom !== undefined ? { bottom: `${coords().bottom}px` } : {}),
            }}
          >
            <div class="agy-quota-popover-head">
              <div class="agy-quota-popover-title-wrap">
                <span class="agy-quota-popover-title">
                  {accountLabel() ? `Codex 用量 · ${accountLabel()}` : "Codex 用量"}
                </span>
                <Show when={snapshot()?.planType}>
                  {(plan) => <span class="agy-account-tier-chip">{plan()}</span>}
                </Show>
                <Show when={snapshot()}>
                  {(snap) => (
                    <span class="agy-quota-updated">
                      {formatQuotaUpdatedAgo(snap().fetchedAt, nowMs())}更新
                    </span>
                  )}
                </Show>
              </div>
              <button
                type="button"
                class={["agy-account-icon-btn", { "agy-quota-spin": loading() }]}
                title="立即刷新用量"
                disabled={loading()}
                onClick={() => void refreshCodexQuota(true, targetAccountId())}
              >
                <IconRefresh size={13} />
              </button>
            </div>

            <div class="agy-quota-popover-body">
              <Show
                when={snapshot() && snapshot()!.groups.length > 0}
                fallback={
                  <div class="agy-quota-empty">
                    {loading() ? "正在查询剩余额度…" : "暂无用量数据，点击右上角刷新重试。"}
                  </div>
                }
              >
                <For each={snapshot()!.groups}>
                  {(group, idx) => {
                    const isPrimary = () => idx() === 0;
                    const buckets = () => pickQuotaBuckets(group);
                    const rows = () =>
                      [
                        buckets().fiveHour
                          ? { label: buckets().fiveHour!.name || "5h 限额", bucket: buckets().fiveHour! }
                          : null,
                        buckets().weekly
                          ? { label: buckets().weekly!.name || "周限额", bucket: buckets().weekly! }
                          : null,
                      ].filter((r): r is NonNullable<typeof r> => r !== null);

                    return (
                      <div class={["agy-quota-group", { current: isPrimary() }]}>
                        <div class="agy-quota-group-head" title={group.description ?? undefined}>
                          <span class="agy-quota-group-name">
                            {shortQuotaGroupName(group.name)}
                          </span>
                          <Show when={isPrimary()}>
                            <span class="agy-quota-current-chip">主额度</span>
                          </Show>
                        </div>
                        <For each={rows()}>
                          {(row) => {
                            const tone = () => quotaTone(row.bucket.remainingPercent);
                            const resetText = () => {
                              const cd = formatQuotaResetCountdown(row.bucket.resetTime, nowMs());
                              if (cd) return cd === "即将重置" ? cd : `${cd}后重置`;
                              return row.bucket.remainingPercent >= 100 ? "满额" : "";
                            };
                            return (
                              <div class="agy-quota-row" title={row.bucket.description ?? undefined}>
                                <div class="agy-quota-row-top">
                                  <span class="agy-quota-row-label">{row.label}</span>
                                  <span class="agy-quota-row-meta">
                                    <Show when={resetText()}>
                                      {(hint) => <span class="agy-quota-reset">{hint()}</span>}
                                    </Show>
                                    <span class={`agy-quota-row-pct ${tone()}`}>
                                      {row.bucket.remainingPercent}%
                                    </span>
                                  </span>
                                </div>
                                <div class="agy-quota-track" aria-hidden="true">
                                  <div
                                    class={`agy-quota-fill ${tone()}`}
                                    style={{ width: `${row.bucket.remainingPercent}%` }}
                                  />
                                </div>
                              </div>
                            );
                          }}
                        </For>
                      </div>
                    );
                  }}
                </For>
              </Show>
            </div>

            <Show when={errorMsg()}>
              {(err) => (
                <div class="agy-account-status error" role="status">
                  {err()}
                </div>
              )}
            </Show>
          </div>
        </Portal>
      </Show>
    </>
  );
}
