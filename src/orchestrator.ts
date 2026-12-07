import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { createStore, flush, reconcile } from "solid-js";
import type { ModelChoice } from "./types";

// ======================== Types (Contract B) ========================

export type DelegateTargetMode = "model" | "existing_thread";
export type DelegateRunnerKind = "lyra" | "antigravity_acp";
export type DelegateStageOwner = "self" | "target";
export type DelegationStatus = "running" | "completed" | "failed" | "cancelled";

export interface DelegateTarget {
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

// ======================== Reactive Store ========================

export interface DelegateStoreState {
  loaded: boolean;
  sessions: Record<string, SessionDelegateConfig>;
  presets: DelegatePreset[];
  activities: DelegationActivity[];
  stickyThreads: Record<string, string>;
}

export const [delegateState, setDelegateState] = createStore<DelegateStoreState>({
  loaded: false,
  sessions: {},
  presets: [],
  activities: [],
  stickyThreads: {},
});

let snapshotSeq = 0;

export function applyDelegateSnapshot(snap: DelegateSnapshot): void {
  const nextSessions = snap.sessions ?? {};
  const nextPresets = Array.isArray(snap.presets) ? snap.presets : [];
  const nextActivities = Array.isArray(snap.activities) ? snap.activities : [];
  const nextSticky = snap.stickyThreads ?? {};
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

export function getSessionDelegateConfig(
  threadId: string | null | undefined,
): SessionDelegateConfig | null {
  if (!threadId) return null;
  return delegateState.sessions[threadId] ?? null;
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
  resetBriefSentRevision(threadId);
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
  flush(() => {
    setDelegateState((s) => {
      const idx = s.presets.findIndex((item) => item.id === presetId);
      if (idx >= 0) s.presets.splice(idx, 1);
    });
  });
}

export function cancelDelegateActivity(activityId: string): Promise<void> {
  return invoke<void>("delegate_cancel_activity", { activityId });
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

export function delegateBuildBrief(threadId: string): Promise<string | null> {
  return invoke<string | null>("delegate_build_brief", { threadId });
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

const lastSentRevision = new Map<string, number>();

export function getBriefSentRevision(threadId: string): number | undefined {
  return lastSentRevision.get(threadId);
}

export function restoreBriefSentRevision(threadId: string, prev: number | undefined): void {
  if (!threadId) return;
  if (prev === undefined) lastSentRevision.delete(threadId);
  else lastSentRevision.set(threadId, prev);
}

export function resetBriefSentRevision(threadId?: string): void {
  if (threadId === undefined) lastSentRevision.clear();
  else lastSentRevision.delete(threadId);
}

/**
 * 若当前会话启用了指挥配置且最新 revision 尚未随终端提示词发送，
 * 向后端获取精简指挥说明并记录已发送 revision（重复调用同 revision 返回 null）。
 */
export async function buildBriefIfPending(threadId: string): Promise<string | null> {
  if (!threadId) return null;
  const config = getSessionDelegateConfig(threadId);
  if (!config || !config.enabled || config.targets.length === 0) return null;
  if (lastSentRevision.get(threadId) === config.revision) return null;
  const brief = await delegateBuildBrief(threadId);
  const trimmed = brief?.trim() ?? "";
  if (!trimmed) return null;
  lastSentRevision.set(threadId, config.revision);
  return trimmed;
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

// ======================== Smart GPT Detection & 3 Quick Templates ========================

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
          makeGptTarget("接收清晰提示词后自主规划并完成执行，返回明确结果与改动摘要。"),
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
          makeGptTarget("按方案精准修改代码并运行必要检查，清晰回报改动与验证输出。"),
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
          makeGptTarget("负责具体实现、排查或修改代码，完成后清晰说明改动文件与验证结果。"),
        ],
        stages: [],
      }),
    },
  ];
}
