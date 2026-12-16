import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { createStore, flush, reconcile } from "solid-js";
import { splitEffort } from "./modelEfforts";
import { isAgySlashUiCommand } from "./agyTerminalPrompt";
import type { ModelChoice, TerminalCliKind, TerminalMenuItem } from "./types";

// ======================== Types (Contract B) ========================

export type DelegateTargetMode = "model" | "existing_thread";
export type DelegateRunnerKind = "lyra" | "antigravity_acp" | `${TerminalCliKind}_cli`;
export type DelegateStageOwner = "self" | "target";
export type DelegationStatus = "running" | "completed" | "failed" | "cancelled";

export interface DelegateTarget {
  advisorRole?: "planner" | "verifier";
  terminalMenuId?: string;
  terminalAccountId?: string;
  id: string;
  alias: string;
  name: string;
  mode: DelegateTargetMode;
  runner: DelegateRunnerKind;
  model: string;
  reasoningEffort: string;
  agyAccountId: string;
  targetThreadId: string;
  roleNote: string;
  reuseSession: boolean;
  autoConfirm: boolean;
}

export interface DelegateStage {
  id: string;
  name: string;
  owner: DelegateStageOwner;
  targetAlias: string;
  note: string;
}

export interface SessionDelegateConfig {
  threadId: string;
  enabled: boolean;
  targets: DelegateTarget[];
  stages: DelegateStage[];
  revision: number;
  updatedAt: number;
}

export interface SessionDelegateConfigInput {
  threadId: string;
  enabled: boolean;
  targets: DelegateTarget[];
  stages: DelegateStage[];
}

export interface SessionDelegateDraft {
  enabled: boolean;
  targets: DelegateTarget[];
  stages: DelegateStage[];
}

export interface DelegatePreset {
  id: string;
  name: string;
  description: string;
  targets: DelegateTarget[];
  stages: DelegateStage[];
  createdAt: number;
  updatedAt: number;
}

export interface DelegatePresetInput {
  id?: string | null;
  name: string;
  description: string;
  targets: DelegateTarget[];
  stages: DelegateStage[];
}

export interface DelegationActivity {
  id: string;
  commanderThreadId: string;
  targetAlias: string;
  targetName: string;
  agentKind: string;
  model: string;
  threadId: string;
  status: DelegationStatus;
  turns: number;
  promptPreview: string;
  outputPreview: string;
  error?: string | null;
  startedAt: number;
  updatedAt: number;
  finishedAt?: number | null;
}

export interface DelegateSnapshot {
  sessions: Record<string, SessionDelegateConfig>;
  presets: DelegatePreset[];
  activities: DelegationActivity[];
  stickyThreads?: Record<string, string>;
}

export interface DelegateBriefPayload {
  revision: number;
  enabled: boolean;
  brief: string;
}

export interface PreparedTerminalPrompt {
  payload: string;
  injected: boolean;
  commit: () => void;
  rollback: () => void;
}

// ======================== Reactive Store ========================

export interface DelegateStoreState {
  loaded: boolean;
  sessions: Record<string, SessionDelegateConfig>;
  presets: DelegatePreset[];
  activities: DelegationActivity[];
  stickyThreads: Record<string, string>;
  /** 新会话草稿页（HomeView）尚未落库的指挥配置 */
  newSessionDraft: SessionDelegateDraft | null;
  /** 乐观创建中的占位会话（__pending__*）的指挥配置镜像，避免进入聊天页瞬间闪烁 */
  pendingThreadDrafts: Record<string, SessionDelegateDraft>;
}

export const [delegateState, setDelegateState] = createStore<DelegateStoreState>({
  loaded: false,
  sessions: {},
  presets: [],
  activities: [],
  stickyThreads: {},
  newSessionDraft: null,
  pendingThreadDrafts: {},
});

let snapshotSeq = 0;
const lastSentRevision = new Map<string, number>();
const revocationPending = new Set<string>();
const briefStateEpoch = new Map<string, number>();

function getBriefEpoch(threadId: string): number {
  return briefStateEpoch.get(threadId) ?? 0;
}

function bumpBriefEpoch(threadId?: string): number {
  if (threadId === undefined) {
    const ids = new Set<string>([
      ...briefStateEpoch.keys(),
      ...lastSentRevision.keys(),
      ...revocationPending.keys(),
    ]);
    for (const id of ids) {
      briefStateEpoch.set(id, (briefStateEpoch.get(id) ?? 0) + 1);
    }
    return 0;
  }
  const next = (briefStateEpoch.get(threadId) ?? 0) + 1;
  briefStateEpoch.set(threadId, next);
  return next;
}

export function applyDelegateSnapshot(snap: DelegateSnapshot): void {
  const nextSessions = snap.sessions ?? {};
  const nextPresets = Array.isArray(snap.presets) ? snap.presets : [];
  const nextActivities = Array.isArray(snap.activities) ? snap.activities : [];
  const nextSticky = snap.stickyThreads ?? {};
  const wasLoaded = delegateState.loaded;
  const prevSessions = delegateState.sessions;

  for (const [tid, sent] of [...lastSentRevision.entries()]) {
    const prevCfg = prevSessions[tid];
    const nextCfg = nextSessions[tid];
    if (sent <= 0) {
      lastSentRevision.delete(tid);
      bumpBriefEpoch(tid);
      continue;
    }
    if (!nextCfg) {
      lastSentRevision.delete(tid);
      if (prevCfg || !wasLoaded) {
        revocationPending.add(tid);
      }
      bumpBriefEpoch(tid);
      continue;
    }
    const nextActive = Boolean(nextCfg.enabled);
    if (nextActive && nextCfg.revision < sent) {
      lastSentRevision.delete(tid);
      revocationPending.add(tid);
      bumpBriefEpoch(tid);
    }
  }

  flush(() => {
    setDelegateState((s) => {
      s.loaded = true;
      for (const key of Object.keys(s.sessions)) {
        if (!(key in nextSessions)) delete s.sessions[key];
      }
      for (const [key, cfg] of Object.entries(nextSessions)) {
        s.sessions[key] = cfg;
      }
      for (const key of Object.keys(s.stickyThreads)) {
        if (!(key in nextSticky)) delete s.stickyThreads[key];
      }
      for (const [key, tid] of Object.entries(nextSticky)) {
        s.stickyThreads[key] = tid;
      }
      reconcile(nextPresets, "id")(s.presets);
      reconcile(nextActivities, "id")(s.activities);
    });
  });
}

export function applyDelegateActivityUpdate(activity: DelegationActivity): void {
  if (!activity?.id) return;
  flush(() => {
    setDelegateState((s) => {
      const idx = s.activities.findIndex((item) => item.id === activity.id);
      if (idx >= 0) {
        s.activities[idx] = activity;
      } else {
        s.activities.unshift(activity);
        if (s.activities.length > 100) s.activities.length = 100;
      }
    });
  });
}

const PENDING_DELEGATE_THREAD_PREFIX = "__pending__";

export function isPendingDelegateThreadId(threadId: string | null | undefined): boolean {
  return Boolean(threadId && threadId.startsWith(PENDING_DELEGATE_THREAD_PREFIX));
}

export function getNewSessionDelegateDraft(): SessionDelegateDraft | null {
  return delegateState.newSessionDraft;
}

let newSessionDraftWriteEpoch = 0;

export function setNewSessionDelegateDraft(draft: SessionDelegateDraft | null): void {
  newSessionDraftWriteEpoch += 1;
  const next = draft
    ? {
        enabled: Boolean(draft.enabled),
        targets: cloneTargets(draft.targets),
        stages: cloneStages(draft.stages),
      }
    : null;
  flush(() => {
    setDelegateState((s) => {
      s.newSessionDraft = next;
    });
  });
}

export function clearNewSessionDelegateDraft(): void {
  setNewSessionDelegateDraft(null);
}

/** 取出并清空新会话指挥草稿；仅在已启用且包含有效目标时返回，未启用则返回 null。 */
export function takeNewSessionDelegateDraft(): SessionDelegateDraft | null {
  const current = delegateState.newSessionDraft;
  if (!current) return null;
  const active =
    current.enabled && current.targets.length > 0
      ? {
          enabled: true,
          targets: cloneTargets(current.targets),
          stages: cloneStages(current.stages),
        }
      : null;
  setNewSessionDelegateDraft(null);
  return active;
}

/** 创建会话失败回退到首页时恢复未落库的指挥草稿（若用户已重新配置则不覆盖）。 */
export function restoreNewSessionDelegateDraftIfEmpty(
  draft: SessionDelegateDraft | null | undefined,
): void {
  if (!draft || !draft.enabled || draft.targets.length === 0) return;
  if (delegateState.newSessionDraft) return;
  setNewSessionDelegateDraft(draft);
}

/** 从已有会话点击「新会话」时复制它启用的规划器/验证器配置；未启用则清空，避免旧草稿泄漏。 */
export function inheritSessionDelegateDraft(threadId: string | null | undefined): void {
  if (!threadId) return;
  const apply = () => {
    const cfg = getSessionDelegateConfig(threadId);
    const inherited = cfg?.enabled
      ? {
          enabled: true,
          targets: cloneTargets(cfg.targets.filter((t) => !t.advisorRole || t.model.trim())),
          stages: cloneStages(cfg.stages),
        }
      : null;
    setNewSessionDelegateDraft(inherited);
  };
  apply();
  // 首次打开应用时指挥快照可能尚未拉回：拉回后若用户还没动过草稿，再补一次继承。
  if (!delegateState.loaded) {
    const epoch = newSessionDraftWriteEpoch;
    void ensureDelegateSnapshot().then(() => {
      if (newSessionDraftWriteEpoch === epoch) apply();
    });
  }
}

/** 首次启动时快照可能并发拉取：只允许一个请求在飞，后续调用复用同一个 Promise。 */
let delegateSnapshotInFlight: Promise<void> | null = null;

/** 草稿页（HomeView）显示指挥条前确保后端快照已加载，否则继承的配置会延迟出现。 */
export async function ensureDelegateSnapshot(): Promise<void> {
  if (delegateState.loaded) return;
  if (!delegateSnapshotInFlight) {
    delegateSnapshotInFlight = refreshDelegateSnapshot()
      .then(() => undefined)
      .catch(() => {})
      .finally(() => { delegateSnapshotInFlight = null; });
  }
  await delegateSnapshotInFlight;
}

export function setPendingThreadDelegateDraft(
  pendingThreadId: string,
  draft: SessionDelegateDraft | null | undefined,
): void {
  if (!pendingThreadId || !draft?.enabled || draft.targets.length === 0) return;
  const next: SessionDelegateDraft = {
    enabled: true,
    targets: cloneTargets(draft.targets),
    stages: cloneStages(draft.stages),
  };
  flush(() => {
    setDelegateState((s) => {
      s.pendingThreadDrafts[pendingThreadId] = next;
    });
  });
}

export function clearPendingThreadDelegateDraft(pendingThreadId: string): void {
  if (!pendingThreadId || !(pendingThreadId in delegateState.pendingThreadDrafts)) return;
  flush(() => {
    setDelegateState((s) => {
      delete s.pendingThreadDrafts[pendingThreadId];
    });
  });
}

export async function applyDelegateDraftToThread(
  threadId: string,
  draft: SessionDelegateDraft | null | undefined,
): Promise<SessionDelegateConfig | null> {
  if (!threadId || !draft?.enabled || draft.targets.length === 0) return null;
  return setSessionDelegateConfig({
    threadId,
    enabled: true,
    targets: cloneTargets(draft.targets),
    stages: cloneStages(draft.stages),
  });
}

export function getSessionDelegateConfig(
  threadId: string | null | undefined,
): SessionDelegateConfig | null {
  if (!threadId) return null;
  const saved = delegateState.sessions[threadId];
  if (saved) return saved;
  const pending = delegateState.pendingThreadDrafts[threadId];
  if (pending) {
    return {
      threadId,
      enabled: pending.enabled,
      targets: pending.targets,
      stages: pending.stages,
      revision: 0,
      updatedAt: 0,
    };
  }
  return null;
}

export function getSessionActivities(
  threadId: string | null | undefined,
): DelegationActivity[] {
  if (!threadId) return [];
  return delegateState.activities
    .filter((item) => item.commanderThreadId === threadId)
    .slice()
    .sort((a, b) => {
      const aRunning = a.status === "running" ? 1 : 0;
      const bRunning = b.status === "running" ? 1 : 0;
      if (aRunning !== bRunning) return bRunning - aRunning;
      return (b.updatedAt || b.startedAt) - (a.updatedAt || a.startedAt);
    });
}

export function hasStickyTargetSession(
  commanderThreadId: string | null | undefined,
  targetAlias?: string | null,
): boolean {
  if (!commanderThreadId) return false;
  const alias = targetAlias?.trim().toLowerCase() ?? "";
  const prefix = `${commanderThreadId}::`;
  for (const [key, tid] of Object.entries(delegateState.stickyThreads)) {
    if (!tid || !key.startsWith(prefix)) continue;
    if (!alias || key.slice(prefix.length).toLowerCase() === alias) return true;
  }
  return false;
}

// ======================== Tauri IPC & Events ========================

export const EV_DELEGATE_CHANGED = "delegate:changed";
export const EV_DELEGATE_ACTIVITY = "delegate:activity";

export function fetchDelegateSnapshot(): Promise<DelegateSnapshot> {
  return invoke<DelegateSnapshot>("delegate_snapshot");
}

export async function refreshDelegateSnapshot(): Promise<DelegateSnapshot> {
  const seq = ++snapshotSeq;
  const snap = await fetchDelegateSnapshot();
  if (seq === snapshotSeq) {
    applyDelegateSnapshot(snap);
  }
  return snap;
}

export async function setSessionDelegateConfig(
  config: SessionDelegateConfigInput,
): Promise<SessionDelegateConfig> {
  const saved = await invoke<SessionDelegateConfig>("delegate_set_session_config", { config });
  snapshotSeq += 1;
  const prevSent = lastSentRevision.get(saved.threadId);
  if (saved.enabled && prevSent !== undefined && saved.revision < prevSent) {
    lastSentRevision.delete(saved.threadId);
    revocationPending.add(saved.threadId);
    bumpBriefEpoch(saved.threadId);
  }
  flush(() => {
    setDelegateState((s) => {
      s.loaded = true;
      s.sessions[saved.threadId] = saved;
    });
  });
  return saved;
}

export async function clearSessionDelegateConfig(threadId: string): Promise<void> {
  await invoke<void>("delegate_clear_session_config", { threadId });
  snapshotSeq += 1;
  if ((lastSentRevision.get(threadId) ?? 0) > 0) {
    revocationPending.add(threadId);
  }
  lastSentRevision.delete(threadId);
  bumpBriefEpoch(threadId);
  const prefix = `${threadId}::`;
  flush(() => {
    setDelegateState((s) => {
      delete s.sessions[threadId];
      for (const key of Object.keys(s.stickyThreads)) {
        if (key.startsWith(prefix)) delete s.stickyThreads[key];
      }
    });
  });
}

export async function saveDelegatePreset(preset: DelegatePresetInput): Promise<DelegatePreset> {
  const saved = await invoke<DelegatePreset>("delegate_save_preset", { preset });
  snapshotSeq += 1;
  flush(() => {
    setDelegateState((s) => {
      const idx = s.presets.findIndex((item) => item.id === saved.id);
      if (idx >= 0) {
        s.presets[idx] = saved;
      } else {
        s.presets.unshift(saved);
      }
    });
  });
  return saved;
}

export async function deleteDelegatePreset(presetId: string): Promise<void> {
  await invoke<void>("delegate_delete_preset", { presetId });
  snapshotSeq += 1;
  flush(() => {
    setDelegateState((s) => {
      const idx = s.presets.findIndex((item) => item.id === presetId);
      if (idx >= 0) s.presets.splice(idx, 1);
    });
  });
}

export async function cancelDelegateActivity(activityId: string): Promise<void> {
  snapshotSeq += 1;
  await invoke<void>("delegate_cancel_activity", { activityId });
}

export async function resetDelegateTargetSession(
  commanderThreadId: string,
  targetAlias?: string | null,
): Promise<void> {
  const normalizedAlias = targetAlias?.trim() ? targetAlias.trim() : null;
  await invoke<void>("delegate_reset_target_session", {
    commanderThreadId,
    targetAlias: normalizedAlias,
  });
  snapshotSeq += 1;
  const prefix = `${commanderThreadId}::`;
  flush(() => {
    setDelegateState((s) => {
      for (const key of Object.keys(s.stickyThreads)) {
        if (!key.startsWith(prefix)) continue;
        if (!normalizedAlias || key.slice(prefix.length).toLowerCase() === normalizedAlias.toLowerCase()) {
          delete s.stickyThreads[key];
        }
      }
    });
  });
}

export function delegateBuildBrief(
  threadId: string,
  lastSentRevision?: number | null,
): Promise<DelegateBriefPayload | null> {
  return invoke<DelegateBriefPayload | null>("delegate_build_brief", {
    threadId,
    lastSentRevision: lastSentRevision ?? null,
  });
}

export function onDelegateChanged(
  cb: (payload: { reason: string }) => void,
): Promise<() => void> {
  return listen<{ reason: string }>(EV_DELEGATE_CHANGED, (event) => {
    cb(event.payload ?? { reason: "" });
  });
}

export function onDelegateActivity(
  cb: (activity: DelegationActivity) => void,
): Promise<() => void> {
  return listen<DelegationActivity>(EV_DELEGATE_ACTIVITY, (event) => {
    if (event.payload) cb(event.payload);
  });
}

// ======================== Terminal Brief Injection Dedup ========================

const LEADING_SLASH_PROMPT_RE = /^\/[a-zA-Z0-9._-]+(?=\s)/;
const noop = () => {};

export function getBriefSentRevision(threadId: string): number | undefined {
  return lastSentRevision.get(threadId);
}

export function restoreBriefSentRevision(threadId: string, prev: number | undefined): void {
  if (!threadId) return;
  bumpBriefEpoch(threadId);
  if (prev === undefined) lastSentRevision.delete(threadId);
  else lastSentRevision.set(threadId, prev);
}

export function resetBriefSentRevision(threadId?: string): void {
  if (threadId === undefined) {
    bumpBriefEpoch();
    lastSentRevision.clear();
    revocationPending.clear();
  } else {
    bumpBriefEpoch(threadId);
    lastSentRevision.delete(threadId);
    revocationPending.delete(threadId);
  }
}

export function combineTerminalPromptWithDelegateBrief(payload: string, brief: string): string {
  const trimmedBrief = brief.trim();
  if (!trimmedBrief) return payload;
  const trimmedStart = payload.trimStart();
  if (LEADING_SLASH_PROMPT_RE.test(trimmedStart)) {
    return `${trimmedStart}\n\n${trimmedBrief}`;
  }
  return `${trimmedBrief}\n\n${payload}`;
}

async function fetchPendingDelegateBrief(
  threadId: string,
): Promise<{ brief: string; commit: () => void; rollback: () => void } | null> {
  if (!threadId) return null;
  const startEpoch = getBriefEpoch(threadId);
  const startPrevSent = lastSentRevision.get(threadId);
  const startPrevRevocation = revocationPending.has(threadId);
  const config = getSessionDelegateConfig(threadId);
  const isEnabledConfig = Boolean(config?.enabled);
  const needsCheck =
    !delegateState.loaded ||
    (isEnabledConfig && startPrevSent !== config!.revision) ||
    (!isEnabledConfig && ((startPrevSent ?? 0) > 0 || startPrevRevocation));
  if (!needsCheck) return null;

  const lastSentForBackend =
    startPrevSent !== undefined
      ? startPrevSent
      : startPrevRevocation
        ? isEnabledConfig
          ? 0
          : 1
        : null;

  const res = await delegateBuildBrief(threadId, lastSentForBackend);
  const brief = res?.brief?.trim() ?? "";
  if (!res || !brief) return null;

  const currentSent = lastSentRevision.get(threadId);
  const currentRevocation = revocationPending.has(threadId);
  const liveCfg = getSessionDelegateConfig(threadId);
  if (res.enabled) {
    if (delegateState.loaded && !liveCfg?.enabled) return null;
    if (
      getBriefEpoch(threadId) !== startEpoch &&
      currentSent !== undefined &&
      currentSent >= res.revision &&
      !currentRevocation
    ) {
      return null;
    }
  } else {
    if (delegateState.loaded && liveCfg?.enabled) return null;
    if (getBriefEpoch(threadId) !== startEpoch && (currentSent ?? 0) <= 0 && !currentRevocation) {
      return null;
    }
  }

  const prevSent = lastSentRevision.get(threadId);
  const prevRevocation = revocationPending.has(threadId);
  if (res.enabled) {
    lastSentRevision.set(threadId, res.revision);
    revocationPending.delete(threadId);
  } else {
    lastSentRevision.delete(threadId);
    revocationPending.delete(threadId);
  }
  const committedEpoch = bumpBriefEpoch(threadId);

  let settled = false;
  let rolledBack = false;
  const commit = () => {
    settled = true;
  };
  const rollback = () => {
    if (settled || rolledBack) return;
    if (getBriefEpoch(threadId) !== committedEpoch) return;
    rolledBack = true;
    if (prevSent === undefined) lastSentRevision.delete(threadId);
    else lastSentRevision.set(threadId, prevSent);
    if (prevRevocation) revocationPending.add(threadId);
    else revocationPending.delete(threadId);
    bumpBriefEpoch(threadId);
  };

  return { brief, commit, rollback };
}

/**
 * 统一的终端提示词指挥说明注入入口：
 * - 即使 delegateState 尚未完成初始快照加载，也会向后端校验当前会话配置；
 * - 覆盖首次注入、配置 revision 变更更新，以及关闭/清空后的一次性撤销提示；
 * - 保留以斜杠命令开头的提示词（如 `/plan ...`、`/swarm ...`）首字符 `/` 在 0 号位；
 * - 若终端写入失败，调用方可执行返回的 `rollback()` 无损回滚已提交状态。
 */
export async function prepareTerminalPromptWithDelegateBrief(
  threadId: string,
  payload: string,
): Promise<PreparedTerminalPrompt> {
  if (!threadId || !payload.trim() || isAgySlashUiCommand(payload)) {
    return { payload, injected: false, commit: noop, rollback: noop };
  }
  try {
    const pending = await fetchPendingDelegateBrief(threadId);
    if (!pending) {
      return { payload, injected: false, commit: noop, rollback: noop };
    }
    return {
      payload: combineTerminalPromptWithDelegateBrief(payload, pending.brief),
      injected: true,
      commit: pending.commit,
      rollback: pending.rollback,
    };
  } catch {
    // 指挥说明构建失败不阻塞正常提示词发送
    return { payload, injected: false, commit: noop, rollback: noop };
  }
}

/**
 * 兼容旧调用方：若当前会话有待发送的指挥配置说明（或一次性关闭撤销提示），
 * 向后端获取文本并记录已发送 revision（重复调用同 revision 返回 null）。
 */
export async function buildBriefIfPending(threadId: string): Promise<string | null> {
  const pending = await fetchPendingDelegateBrief(threadId);
  return pending?.brief ?? null;
}

// ======================== Labels, Formatting & Draft Builders ========================

export const DELEGATION_STATUS_META: Record<
  DelegationStatus,
  { label: string; tone: "running" | "ok" | "error" | "muted" }
> = {
  running: { label: "执行中", tone: "running" },
  completed: { label: "已完成", tone: "ok" },
  failed: { label: "失败", tone: "error" },
  cancelled: { label: "已取消", tone: "muted" },
};

export function shortModelLabel(model?: string | null, choices?: readonly ModelChoice[]): string {
  const raw = (model ?? "").trim();
  if (!raw) return "默认模型";
  const matched = choices?.find((c) => c.value === raw);
  if (matched?.name) return matched.name;
  const parts = raw.split("/");
  if (parts.length >= 2) {
    const base = parts[1];
    const variantIdx = parts.indexOf("variant");
    if (variantIdx >= 0 && parts[variantIdx + 1]) {
      return `${base} · ${parts[variantIdx + 1]}`;
    }
    return base;
  }
  return raw;
}

export function formatElapsed(startedAt: number, finishedAt?: number | null, nowMs = Date.now()): string {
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

export function makeId(prefix: string): string {
  const rand =
    typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
      ? crypto.randomUUID().slice(0, 8)
      : Math.random().toString(36).slice(2, 10);
  return `${prefix}-${rand}`;
}

export function normalizeTargetAlias(raw: string, fallback = "worker"): string {
  const cleaned = raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, "-")
    .replace(/^[-._]+|[-._]+$/g, "");
  return cleaned || fallback;
}

export function createBlankTarget(
  index = 1,
  overrides?: Partial<DelegateTarget>,
): DelegateTarget {
  return {
    id: makeId("tgt"),
    alias: index === 1 ? "gpt" : `worker-${index}`,
    name: index === 1 ? "GPT" : `协作者 ${index}`,
    mode: "model",
    runner: "lyra",
    model: "",
    reasoningEffort: "",
    agyAccountId: "",
    targetThreadId: "",
    roleNote: "",
    reuseSession: true,
    autoConfirm: true,
    ...overrides,
  };
}

export function createBlankStage(
  index = 1,
  overrides?: Partial<DelegateStage>,
): DelegateStage {
  return {
    id: makeId("stg"),
    name: `阶段 ${index}`,
    owner: index === 1 ? "self" : "target",
    targetAlias: "",
    note: "",
    ...overrides,
  };
}

export function cloneTargets(targets: readonly DelegateTarget[]): DelegateTarget[] {
  return targets.map((t) => ({ ...t }));
}

export function cloneStages(stages: readonly DelegateStage[]): DelegateStage[] {
  return stages.map((s) => ({ ...s }));
}

/** Keep both pickers visible when a saved configuration only uses one advisor. */
export function advisorSlots(saved: readonly DelegateTarget[], model = ""): DelegateTarget[] {
  return (["planner", "verifier"] as const).map((role, index) => {
    const previous = saved.find((t) => t.advisorRole === role);
    return previous ? { ...previous } : createBlankTarget(index + 1, {
      advisorRole: role,
      alias: role,
      name: role === "planner" ? "规划器" : "验证器",
      model,
      autoConfirm: false,
    });
  });
}

/** Only managed CLIs expose a readable reply. Never copy arbitrary shell commands into a preset. */
export function terminalAdvisorPick(item: TerminalMenuItem) {
  const { mode } = item;
  if (!item.name.trim() || !item.id.trim() ||
      (mode !== "codex" && mode !== "devin" && mode !== "antigravity")) return undefined;
  const account = mode === "codex" ? item.codexAccountId : mode === "antigravity" ? item.agyAccountId : "";
  return {
    runner: `${mode}_cli` as const,
    terminalMenuId: item.id,
    terminalAccountId: account?.trim() || "",
    model: item.model?.trim() || "",
    agyAccountId: "",
    reasoningEffort: "",
  };
}

export function advisorPicked(target: DelegateTarget): boolean {
  return Boolean(target.terminalMenuId || target.model.trim());
}

export function advisorStages(targets: readonly DelegateTarget[]): DelegateStage[] {
  const stage = (index: number, name: string, role?: DelegateTarget["advisorRole"]) => {
    const target = role && targets.find((t) => t.advisorRole === role && advisorPicked(t));
    return createBlankStage(index, {
      name,
      owner: target ? "target" : "self",
      targetAlias: target?.alias ?? "",
    });
  };
  return [stage(1, "规划", "planner"), stage(2, "实现与测试"), stage(3, "验证", "verifier")];
}

export function shareAdvisorSession(targets: readonly DelegateTarget[]): boolean {
  const [a, b] = targets;
  if (a?.terminalMenuId || b?.terminalMenuId) {
    return Boolean(a?.terminalMenuId && b?.terminalMenuId && a.runner === b.runner &&
      a.model === b.model && (a.terminalAccountId || "") === (b.terminalAccountId || ""));
  }
  const modelId = (t: DelegateTarget) => {
    const model = t.model.trim();
    if (t.runner === "antigravity_acp" && t.reasoningEffort && model.endsWith(`-${t.reasoningEffort}`)) {
      return model.slice(0, -t.reasoningEffort.length - 1).toLowerCase();
    }
    return (splitEffort(model, t.runner === "lyra")?.[0] ?? model).toLowerCase();
  };
  return Boolean(a?.advisorRole && b?.advisorRole && a.model && b.model &&
    a.runner === b.runner && a.agyAccountId === b.agyAccountId && modelId(a) === modelId(b));
}

// ======================== Smart GPT Detection & Quick Templates ========================

/** 从当前已加载的 Lyra 模型列表中自动匹配最适合编码的 GPT / Codex 模型（找不到返回 ""）。 */
export function detectPreferredGptModel(lyraChoices: readonly ModelChoice[]): string {
  if (!lyraChoices || lyraChoices.length === 0) return "";
  const valid = lyraChoices.filter(
    (c) => c.value && !/默认模型|image|live|embed|tts|whisper/i.test(`${c.value} ${c.name}`),
  );
  if (valid.length === 0) return "";

  const score = (c: ModelChoice): number => {
    const v = c.value.toLowerCase();
    const n = c.name.toLowerCase();
    let s = 0;
    if (v.startsWith("local-codex/")) s += 40;
    if (/gpt-5\.4|gpt-5\.3|gpt-5/.test(v) || /gpt-?5/.test(n)) s += 100;
    else if (/codex/.test(v) || /codex/.test(n)) s += 85;
    else if (/gpt-4\.1|gpt-4o|o3|o4/.test(v) || /gpt-?4/.test(n)) s += 70;
    else if (/gpt|openai/.test(v) || /gpt|openai/.test(n)) s += 55;
    if (s === 0) return 0;
    if (/mini|nano|lite/.test(v)) s -= 15;
    if (v.includes("/variant/high")) s += 8;
    else if (!v.includes("/variant/")) s += 5;
    return s;
  };

  let best: ModelChoice | null = null;
  let bestScore = 0;
  for (const choice of valid) {
    const s = score(choice);
    if (s > bestScore) {
      bestScore = s;
      best = choice;
    }
  }
  return best ? best.value : "";
}

export interface BuiltInDelegateTemplate {
  id: string;
  name: string;
  subtitle: string;
  build: () => { targets: DelegateTarget[]; stages: DelegateStage[] };
}

export function createBuiltInDelegateTemplates(
  lyraChoices: readonly ModelChoice[],
): BuiltInDelegateTemplate[] {
  const gptModel = detectPreferredGptModel(lyraChoices);
  const gptHint = gptModel ? shortModelLabel(gptModel, lyraChoices) : "GPT";

  const makeGptTarget = (roleNote: string): DelegateTarget => ({
    id: makeId("tgt"),
    alias: "gpt",
    name: "GPT",
    mode: "model",
    runner: "lyra",
    model: gptModel,
    reasoningEffort: "",
    agyAccountId: "",
    targetThreadId: "",
    roleNote,
    reuseSession: true,
    autoConfirm: true,
  });

  return [
    {
      id: "prompt-only-to-target",
      name: "仅规划提示词 → 交给目标",
      subtitle: `梳理提示词 → 交给 ${gptHint} 直接规划并执行 → 按结果决定续聊`,
      build: () => ({
        targets: [
          makeGptTarget("接收主模型整理好的提示词后自主规划并完成执行，返回明确结果与改动摘要。"),
        ],
        stages: [
          {
            id: makeId("stg"),
            name: "梳理提示词",
            owner: "self",
            targetAlias: "",
            note: "只把需求整理成清晰、可执行的提示词，不自行展开实现",
          },
          {
            id: makeId("stg"),
            name: "按提示词执行",
            owner: "target",
            targetAlias: "gpt",
            note: "交给目标会话直接规划并执行",
          },
          {
            id: makeId("stg"),
            name: "按结果决定继续",
            owner: "self",
            targetAlias: "",
            note: "查看返回结果，如需补充或修改直接在原会话续聊",
          },
        ],
      }),
    },
    {
      id: "plan-implement-verify",
      name: "规划方案 → 交给目标实现 → 验收",
      subtitle: `调研并规划方案 → 交给 ${gptHint} 编码实现 → 验收与续聊迭代`,
      build: () => ({
        targets: [
          makeGptTarget("严格按主模型给出的方案与步骤落地编码实现，不要擅自另起炉灶或重新规划。"),
        ],
        stages: [
          {
            id: makeId("stg"),
            name: "调研并规划方案",
            owner: "self",
            targetAlias: "",
            note: "分析上下文并产出明确的实现方案与步骤",
          },
          {
            id: makeId("stg"),
            name: "按方案编码实现",
            owner: "target",
            targetAlias: "gpt",
            note: "将方案交给目标会话落地实现",
          },
          {
            id: makeId("stg"),
            name: "验收与续聊迭代",
            owner: "self",
            targetAlias: "",
            note: "核对结果与测试，不满意直接续聊原会话修正",
          },
        ],
      }),
    },
    {
      id: "free-delegate",
      name: "自由指挥",
      subtitle: `不固定阶段，自由驱动 ${gptHint} 并依据结果续聊继续`,
      build: () => ({
        targets: [
          makeGptTarget("按当前会话的指令完成工作并返回清晰摘要，支持多轮续聊继续完善。"),
        ],
        stages: [],
      }),
    },
    {
      id: "advisors",
      name: "规划器 → 主模型实现 → 验证器",
      subtitle: "主模型亲自实现与修复，按需配置规划器和验证器。同模型自动共用会话。",
      build: () => {
        const targets = advisorSlots([], gptModel);
        return { targets, stages: advisorStages(targets) };
      },
    },
  ];
}
