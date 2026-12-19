import { useMobileDismiss } from "../starlink/mobileHistory";
import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import { Portal } from "@solidjs/web";
import {
  matchAntigravityQuotaGroup,
  pickQuotaBuckets,
  quotaTone,
} from "../antigravityQuota";
import {
  antigravityQuotaSnapshotFor,
  handoffAgyTerminalThread,
  loginAntigravityAccount,
  modelChoices,
  refreshAntigravityAccounts,
  state,
  syncAntigravityAccount,
} from "../store";
import type { AntigravityAccount } from "../types";
import { IconAntigravity, IconCheck, IconChevron, IconPlus, IconRefresh } from "./icons";

function shortTierLabel(tierName?: string | null): string | null {
  const raw = tierName?.trim();
  if (!raw) return null;
  if (/ultra/i.test(raw)) return "Ultra";
  if (/pro/i.test(raw)) return "Pro";
  if (/enterprise|business/i.test(raw)) return "Enterprise";
  if (/free|standard/i.test(raw)) return "Free";
  return raw;
}

function accountDisplayName(acc: AntigravityAccount): string {
  return acc.label.trim() || acc.email.trim() || "Antigravity 账号";
}

/**
 * 终端会话顶栏的「换号接力」账号浮层：
 * 保留当前账号的终端会话不动，选择另一已保存账号新建独立接力会话，
 * 自动生成脱敏交接文档并在新会话就绪后注入接力指令。
 */
export function TerminalAgyHandoffPicker(props: {
  threadId: string;
  currentAccountId?: string | null;
  model?: string;
}) {
  const [opened, setOpened] = createSignal(false);
  useMobileDismiss(opened, () => { if (!busy()) setOpened(false); });
  const [submittingId, setSubmittingId] = createSignal<string | null>(null);
  const [extraNote, setExtraNote] = createSignal("");
  const [statusMsg, setStatusMsg] = createSignal("");
  const [statusTone, setStatusTone] = createSignal<"info" | "ok" | "error">("info");
  const [coords, setCoords] = createSignal<{ left: number; top?: number; bottom?: number }>({
    left: 12,
    top: 44,
  });

  let triggerRef: HTMLButtonElement | undefined;
  let panelRef: HTMLDivElement | undefined;

  const snap = () => state.antigravityAccounts;
  const accounts = createMemo(() => snap()?.accounts ?? []);
  const currentAccount = createMemo(() => {
    const id = props.currentAccountId?.trim();
    if (!id) return undefined;
    return accounts().find((acc) => acc.id === id);
  });
  const busy = () => submittingId() !== null || state.antigravityAccountBusy;
  const canInteractiveLogin = () =>
    snap()?.canInteractiveLogin ?? /Windows/i.test(navigator.userAgent);

  createEffect(
    () => state.antigravityAccounts === null,
    (needLoad) => {
      if (needLoad) void refreshAntigravityAccounts();
    },
  );

  const modelLabel = createMemo(() => {
    const raw = (props.model ?? "").trim();
    if (!raw) return undefined;
    return modelChoices("antigravity").find((c) => c.value === raw)?.name;
  });

  const cachedFiveHourFor = (accountId: string): { percent: number; tone: "ok" | "warn" | "low" } | null => {
    const snapshot = antigravityQuotaSnapshotFor(accountId);
    if (!snapshot) return null;
    const group = matchAntigravityQuotaGroup(snapshot, props.model ?? "", modelLabel());
    const fiveHour = pickQuotaBuckets(group).fiveHour;
    if (!fiveHour) return null;
    return {
      percent: fiveHour.remainingPercent,
      tone: quotaTone(fiveHour.remainingPercent),
    };
  };

  const triggerText = createMemo(() => {
    if (submittingId()) return "接力中…";
    const cur = currentAccount();
    if (cur) return accountDisplayName(cur);
    return "换号接力";
  });

  const triggerTitle = createMemo(() => {
    const cur = currentAccount();
    if (cur) {
      const parts = [cur.email || cur.label];
      if (cur.tierName) parts.push(cur.tierName);
      return `当前终端账号：${parts.join(" · ")}\n点击选择其他账号新建接力会话`;
    }
    return "点击选择其他 Antigravity 账号新建接力会话";
  });

  const updateCoords = () => {
    const rect = triggerRef?.getBoundingClientRect();
    if (!rect) return;
    const panelWidth = 304;
    const margin = 10;
    const left = Math.max(margin, Math.min(rect.right - panelWidth, window.innerWidth - panelWidth - margin));
    const spaceBelow = window.innerHeight - rect.bottom;
    if (spaceBelow >= 220) {
      setCoords({ left, top: rect.bottom + 8 });
    } else {
      setCoords({ left, bottom: window.innerHeight - rect.top + 8 });
    }
  };

  createEffect(opened, (isOpen) => {
    if (!isOpen) return;
    updateCoords();
    const onPointerDown = (event: MouseEvent) => {
      const target = event.target as Node | null;
      if (target && (triggerRef?.contains(target) || panelRef?.contains(target))) {
        return;
      }
      if (!busy()) setOpened(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busy()) {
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
    if (next) {
      setStatusMsg("");
      void refreshAntigravityAccounts();
    }
  };

  const handleHandoff = async (acc: AntigravityAccount) => {
    if (busy()) return;
    if (props.currentAccountId === acc.id) return;
    setSubmittingId(acc.id);
    setStatusTone("info");
    setStatusMsg(`正在整理交接文档并用 ${accountDisplayName(acc)} 创建新会话…`);
    try {
      await handoffAgyTerminalThread(props.threadId, acc.id, extraNote());
      setExtraNote("");
      setOpened(false);
    } catch (error) {
      setStatusTone("error");
      setStatusMsg(String(error));
    } finally {
      setSubmittingId(null);
    }
  };

  const handleAddAccount = async () => {
    if (busy()) return;
    setStatusTone("info");
    setStatusMsg("请在弹出的 agy 登录窗口完成 Google 授权…");
    try {
      const outcome = await loginAntigravityAccount();
      if (outcome.warning) {
        setStatusTone("error");
        setStatusMsg(outcome.warning);
      } else {
        const added = outcome.snapshot.accounts.find(
          (a) => a.id === outcome.snapshot.activeAccountId,
        );
        setStatusTone("ok");
        setStatusMsg(added ? `已添加 ${accountDisplayName(added)}，点击即可发起接力` : "已登录新账号");
      }
    } catch (error) {
      setStatusTone("error");
      setStatusMsg(String(error));
    }
  };

  const handleSyncTerminal = async () => {
    if (busy()) return;
    setStatusTone("info");
    setStatusMsg("正在同步终端登录…");
    try {
      const outcome = await syncAntigravityAccount();
      if (outcome.warning) {
        setStatusTone("error");
        setStatusMsg(outcome.warning);
      } else {
        setStatusTone("ok");
        setStatusMsg("已同步本机终端登录");
      }
    } catch (error) {
      setStatusTone("error");
      setStatusMsg(String(error));
    }
  };

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        class={["pill", "agy-account-pill", "agy-handoff-pill", { active: opened(), busy: busy() }]}
        title={triggerTitle()}
        aria-haspopup="menu"
        aria-expanded={opened() ? "true" : "false"}
        onClick={toggleOpen}
      >
        <IconAntigravity size={13} />
        <span class="pill-text">{triggerText()}</span>
        <span class="agy-handoff-tag">接力</span>
        <IconChevron size={11} open={opened()} />
      </button>

      <Show when={opened()}>
        <Portal>
          <div
            ref={panelRef}
            class="agy-account-popover agy-handoff-popover"
            role="menu"
            style={{
              left: `${coords().left}px`,
              ...(coords().top !== undefined ? { top: `${coords().top}px` } : {}),
              ...(coords().bottom !== undefined ? { bottom: `${coords().bottom}px` } : {}),
            }}
          >
            <div class="agy-account-popover-head">
              <span class="agy-account-popover-title">
                换号接力
                <Show when={accounts().length > 0}>
                  <span class="agy-account-count">{accounts().length}</span>
                </Show>
              </span>
              <button
                type="button"
                class="agy-account-icon-btn"
                title="刷新账号列表"
                disabled={busy()}
                onClick={() => void refreshAntigravityAccounts()}
              >
                <IconRefresh size={13} />
              </button>
            </div>

            <div class="agy-handoff-hint">
              保留当前会话，使用其他账号新建独立终端并自动带入脱敏交接上下文。
            </div>

            <div class="agy-handoff-note-wrap">
              <input
                type="text"
                class="agy-handoff-note-input"
                placeholder="附加交接说明（可选，如：优先修完单测）"
                value={extraNote()}
                disabled={busy()}
                onInput={(e) => setExtraNote(e.currentTarget.value)}
              />
            </div>

            <div class="agy-account-popover-list">
              <Show
                when={accounts().length > 0}
                fallback={
                  <div class="agy-account-empty">
                    尚未检测到已保存账号，可点击下方登录或同步终端账号。
                  </div>
                }
              >
                <For each={accounts()}>
                  {(acc) => {
                    const isCurrent = () => props.currentAccountId === acc.id;
                    const tier = () => shortTierLabel(acc.tierName);
                    const quota = () => cachedFiveHourFor(acc.id);
                    return (
                      <button
                        type="button"
                        role="menuitem"
                        class={["agy-account-option", { active: isCurrent() }]}
                        disabled={busy() || isCurrent()}
                        onClick={() => void handleHandoff(acc)}
                      >
                        <span class="agy-account-option-check" aria-hidden="true">
                          <Show when={isCurrent()}>
                            <IconCheck size={13} />
                          </Show>
                        </span>
                        <span class="agy-account-option-body">
                          <span class="agy-account-option-top">
                            <span class="agy-account-option-label">{accountDisplayName(acc)}</span>
                            <Show when={tier()}>
                              {(t) => <span class="agy-account-tier-chip">{t()}</span>}
                            </Show>
                            <Show when={isCurrent()}>
                              <span class="agy-handoff-current-chip">当前</span>
                            </Show>
                            <Show when={!isCurrent() && quota()}>
                              {(q) => (
                                <span class={`agy-handoff-quota-chip ${q().tone}`}>
                                  5h {q().percent}%
                                </span>
                              )}
                            </Show>
                          </span>
                          <Show when={acc.email && acc.email !== acc.label}>
                            <span class="agy-account-option-email">{acc.email}</span>
                          </Show>
                        </span>
                      </button>
                    );
                  }}
                </For>
              </Show>
            </div>

            <Show when={statusMsg()}>
              <div class={`agy-account-status ${statusTone()}`} role="status">
                {statusMsg()}
              </div>
            </Show>

            <div class="agy-account-popover-foot">
              <Show when={canInteractiveLogin()}>
                <button
                  type="button"
                  class="agy-account-foot-btn primary"
                  disabled={busy()}
                  onClick={() => void handleAddAccount()}
                >
                  <IconPlus size={12} />
                  <span>添加账号</span>
                </button>
              </Show>
              <button
                type="button"
                class="agy-account-foot-btn"
                disabled={busy()}
                onClick={() => void handleSyncTerminal()}
              >
                <IconRefresh size={12} />
                <span>同步终端</span>
              </button>
            </div>
          </div>
        </Portal>
      </Show>
    </>
  );
}
