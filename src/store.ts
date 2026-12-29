import type { SessionLink } from "./types";
import { newBrowserUuid } from "./browserUuid";
import { nextRunningThread } from "./nextRunningThread";
import { listen } from "@tauri-apps/api/event";
import { message } from "@tauri-apps/plugin-dialog";
import { createSignal, createStore, flush, onFlush, reconcile, snapshot } from "solid-js";
import { LruMap } from "./lruMap";
import { chatReadingPositions } from "./chatReadingPositions";
import { displayHistory, mergeHistoryPage, mergeHistoryTail, type DisplayHistory } from "./threadHistoryPaging";
import { clearPendingWorkspaceBrowsers, openWorkspaceBrowser, applyWorkspaceLayoutFromBackend, getWorkspaceLayoutPrefs, registerWorkspaceLayoutPersist } from "./workspaceLayout";
import { hostWindowTabs, hostWindowTarget } from "./starlink/windowTabs";
import {
  holdStarlinkResumeSync,
  isStarlinkActive,
  markStarlinkInitialSyncReady,
  onStarlinkForegroundResumed,
  onStarlinkReconnected,
} from "./starlink/bridge";
import { isWebStarlinkMode } from "./starlink/env";
import {
  closeTerminalGroup,
  ensureThreadTerminalStarted,
  noteNewRemoteTerminal,
  dispatchRemoteTerminalAsk,
  dispatchRemoteTerminalCancel,
  dispatchRemoteTerminalSend,
} from "./terminalSessions";
import type { AgyAskSubmissionItem } from "./agyTerminalPrompt";
import { applyPendingPreset } from "./layoutStore";
import { api } from "./ipc";
import { migrateStoredModelSelections } from "./modelSelectionMigration";
import { rememberPromptDraft, saveSessionDraft, terminalDraftKey, type PromptDraft } from "./promptDraft";
import { fetchSimpleModeTarget, mergeSimpleModeServerScenes } from "./simpleMode";
import type {
  AntigravityAccount,
  AntigravityAccountsExportResult,
  AntigravityAccountsImportResult,
  AntigravityAccountsSnapshot,
  AntigravityAccountSwitchOutcome,
  AntigravityQuotaSnapshot,
  AgentKind,
  BranchList,
  CodexAccount,
  CodexAccountsExportResult,
  CodexAccountsImportResult,
  CodexAccountsSnapshot,
  CodexAccountSwitchOutcome,
  CodexQuotaSnapshot,
  IncomingRoamRequest,
  IncomingShare,
  Item,
  LiveUsage,
  ModelChoice,
  ModelOptions,
  ModeChoice,
  Peer,
  PeerModels,
  PendingNewSessionSeed,
  PermissionRequest,
  PlanEntry,
  ProjectEntry,
  PromptImage,
  RelayStatus,
  Settings,
  SlashCommand,
  Status,
  TerminalMenuItem,
  TerminalSessionConfig,
  Thread,
  ThreadMeta,
  ToolItem,
  TurnEvent,
  UpdateInfo,
  UpdateOp,
  UpdateProgress,
} from "./types";
import { ALL_AGENT_KINDS, isSupportedAgentKind, SCENES, type ModelTarget, type SceneKey, type SceneModels } from "./types";
export { ALL_AGENT_KINDS } from "./types";
import { isScratch, resolveTerminalMenuId, scratchParent, threadCliKind } from "./utils";
import { taskChains } from "./taskChains";
import { latestFireStage } from "./threadDisplay";
import { buildEasyPrompt, buildIntegrateModelPrompt, buildPlanPrompt, buildSetupImagePrompt, buildGenerateImagePrompt } from "./builtinPrompts";
import { rememberPromptDisplay } from "./promptDisplay";
import { drawChapter, rememberChapter } from "./fateSession";
import { canAccessTheme, isFateTheme, isLightTheme, isThemePref, seriesForTheme, type ThemePref, type ThemeSeries } from "./themes";
import { onScheduleRunUpdated, type ScheduleRunStatus } from "./schedule";
import {
  applyDelegateActivityUpdate,
  applyDelegateDraftToThread,
  clearPendingThreadDelegateDraft,
  inheritSessionDelegateDraft,
  onDelegateActivity,
  onDelegateChanged,
  refreshDelegateSnapshot,
  restoreNewSessionDelegateDraftIfEmpty,
  setPendingThreadDelegateDraft,
  type DelegationStatus,
  type SessionDelegateDraft,
} from "./orchestrator";

/** 界面皮肤：深色星座图（默认）/ 浅色工程图纸 / 炫彩彩虹光谱 */
export type { ThemePref } from "./themes";

const THEME_KEY = "fd:theme";
const MODEL_FAVORITES_KEY = "fd:modelFavorites";

function readThemePref(): ThemePref {
  const saved = localStorage.getItem(THEME_KEY);
  return isThemePref(saved) ? saved : "ink-dark";
}

function applyThemeToDom(theme: ThemePref) {
  document.documentElement.dataset.theme = theme;
}

function readModelFavorites(): string[] {
  try {
    const value = JSON.parse(localStorage.getItem(MODEL_FAVORITES_KEY) ?? "[]");
    return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : [];
  } catch {
    return [];
  }
}

/** 模型收藏以 settings.json 为可靠存储，localStorage 仅用于升级兼容和即时兜底。 */
export const [modelFavoriteIds, setModelFavoriteIds] = createSignal(readModelFavorites());

let localModelMigration: Promise<void> | undefined;
let localModelMigrationFailed = false;
/** Main-window bootstrap awaits this before HomeView reads lastUsed. */
export function migrateLocalModelSelections(): Promise<void> {
  // 迁移结果只用于落盘，不再弹提示：未迁移的选择留在原存储里，等用户自己重选。
  return localModelMigration ??= migrateStoredModelSelections(localStorage, api.migrateModelSelections)
    .catch(() => { localModelMigrationFailed = true; })
    .then(() => { setModelFavoriteIds(readModelFavorites()); });
}

export function toggleModelFavorite(id: string) {
  const next = modelFavoriteIds().includes(id)
    ? modelFavoriteIds().filter((favorite) => favorite !== id)
    : [...modelFavoriteIds(), id];
  setModelFavoriteIds(next);
  localStorage.setItem(MODEL_FAVORITES_KEY, JSON.stringify(next));
  if (!state.settings) return;
  setState(s => { if (s.settings) s.settings.modelFavorites = next; });
  // 只碰收藏字段：整份 setSettings 会和设置弹层正在提交的内容互相覆盖。
  void api.patchUiPreferences({ modelFavorites: next }).catch(error => {
    showToast(`保存收藏模型失败：${String(error)}`);
  });
}

/** 在首屏渲染前调用，按已保存偏好设置主题，避免明暗闪烁 */
export function initTheme() {
  applyThemeToDom(readThemePref());
}

interface AppStore {
  threads: ThreadMeta[];
  projects: ProjectEntry[];
  currentId: string | null;
  /** 当前打开线程的 transcript */
  items: Item[];
  history: DisplayHistory | null;
  plan: PlanEntry[] | null;
  /** Plan 模式产出的 proposed plan：非空时展示「实施此计划」选项 */
  proposedPlan: string | null;
  cwd: string;
  title: string;
  /** 当前线程的模型/模式（"" = 默认） */
  agentKind: AgentKind;
  model: string;
  mode: string;
  reasoningEffort: string;
  /** 当前会话通过 /team:<name> 显式追加的团队 skill（仅本会话生效） */
  teamSkills: string[];
  /** 当前打开线程若是漫游 guest，其对端（host）token；否则 null。用于取对端模型列表 */
  roamingPeer: string | null;
  /** 各会话未读新轮次结论数：每次轮次正常结束且该会话非当前打开则 +1，stage 链各自累计 */
  unreadTurns: Record<string, number>;
  running: Record<string, boolean>;
  /** 后台正在整理该会话的项目记忆（做梦图标） */
  dreaming: Record<string, boolean>;
  /** 提示词队列仍有待发条目（未挂起）的会话；接力空档仍算任务链未结束，由 promptQueue 镜像。 */
  promptQueued: Record<string, boolean>;
  permissions: PermissionRequest[];
  connected: boolean;
  agent: Status["agent"];
  settings: Settings | null;
  modelOptions: Record<AgentKind, ModelOptions | null>;
  logs: string[];
  loadingThread: boolean;
  threadLoadError: string | null;
  liveUsage: LiveUsage | null;
  update: UpdateInfo | null;
  updateStaging: boolean;
  updatePromptAt: number;
  slashCommands: Record<AgentKind, SlashCommand[]>;
  updateProgress: UpdateProgress | null;
  relay: RelayStatus;
  peers: Peer[];
  peerModels: Record<string, PeerModels>;
  peerBranches: Record<string, BranchList>;
  inbox: IncomingShare[];
  inboxPromptAt: number;
  incomingRoams: IncomingRoamRequest[];
  roamingFolders: string[];
  expanded: Record<string, boolean>;
  titleTyping: Record<string, boolean>;
  /** 主区域视图（currentId 非空时优先显示会话，与本字段无关） */
  view: "home" | "schedule" | "knowledge" | "jianpu";
  pendingNewSessionSeed: PendingNewSessionSeed | null;
  homeComposerFocusAt: number;
  theme: ThemePref;
  fateChapter: number | null;
  backendAvailability: Record<string, boolean>;
  antigravityAccounts: AntigravityAccountsSnapshot | null;
  antigravityAccountBusy: boolean;
  antigravityQuota: AntigravityQuotaSnapshot | null;
  antigravityQuotaLoading: boolean;
  antigravityQuotaError: string | null;
  antigravityQuotaByAccount: Record<string, AntigravityQuotaSnapshot | null>;
  antigravityQuotaLoadingByAccount: Record<string, boolean>;
  antigravityQuotaErrorByAccount: Record<string, string | null>;
  codexAccounts: CodexAccountsSnapshot | null;
  codexAccountBusy: boolean;
  codexQuota: CodexQuotaSnapshot | null;
  codexQuotaLoading: boolean;
  codexQuotaError: string | null;
  codexQuotaByAccount: Record<string, CodexQuotaSnapshot | null>;
  codexQuotaLoadingByAccount: Record<string, boolean>;
  codexQuotaErrorByAccount: Record<string, string | null>;
}

const initialTheme = readThemePref();
export const [state, setState] = createStore<AppStore>({
  threads: [],
  projects: [],
  currentId: null,
  items: [],
  history: null,
  plan: null,
  proposedPlan: null,
  cwd: "",
  title: "",
  agentKind: "lyra",
  model: "",
  mode: "",
  reasoningEffort: "",
  teamSkills: [],
  roamingPeer: null,
  running: {},
  dreaming: {},
  promptQueued: {},
  permissions: [],
  connected: false,
  agent: null,
  settings: null,
  modelOptions: { lyra: null, antigravity: null },
  logs: [],
  loadingThread: false,
  threadLoadError: null,
  liveUsage: null,
  update: null,
  updateStaging: false,
  updatePromptAt: 0,
  slashCommands: { lyra: [], antigravity: [] },
  updateProgress: null,
  relay: { enabled: false, connected: false },
  peers: [],
  peerModels: {},
  peerBranches: {},
  inbox: [],
  inboxPromptAt: 0,
  incomingRoams: [],
  roamingFolders: [],
  expanded: {},
  titleTyping: {},
  unreadTurns: {},
  view: "home",
  pendingNewSessionSeed: null,
  homeComposerFocusAt: 0,
  theme: initialTheme,
  fateChapter: isFateTheme(initialTheme) ? drawChapter(null) : null,
  backendAvailability: {},
  antigravityAccounts: null,
  antigravityAccountBusy: false,
  antigravityQuota: null,
  antigravityQuotaLoading: false,
  antigravityQuotaError: null,
  antigravityQuotaByAccount: {},
  antigravityQuotaLoadingByAccount: {},
  antigravityQuotaErrorByAccount: {},
  codexAccounts: null,
  codexAccountBusy: false,
  codexQuota: null,
  codexQuotaLoading: false,
  codexQuotaError: null,
  codexQuotaByAccount: {},
  codexQuotaLoadingByAccount: {},
  codexQuotaErrorByAccount: {},
});

// 写入期间只保留最后一次选择，旧的 settings:changed 仍可同步其他偏好但不回写过期主题。
let pendingTheme: ThemePref | undefined;

/**
 * 把主题持久化到后端 settings.json：localStorage 在 WebView2 里是惰性落盘，
 * 自更新重启/异常退出可能丢失最近一次写入（表现为「主题有时没保存」）。
 * 后端 settings.json 由 Rust 同步写盘，作为可靠的真相来源。
 * 只发 patch：整份 setSettings 会跑设置校验/热键重注册，并可能用旧快照盖回其他字段。
 */
async function persistThemeToBackend(theme: ThemePref) {
  const writing = pendingTheme !== undefined;
  pendingTheme = theme;
  if (writing) return;
  while (pendingTheme !== undefined) {
    const saving: ThemePref = pendingTheme;
    try {
      await api.patchUiPreferences({ theme: saving });
    } catch (error) {
      if (pendingTheme === saving) showToast(`保存主题失败：${String(error)}`);
    }
    if (pendingTheme === saving) pendingTheme = undefined;
  }
}

/** 只改本地：localStorage + DOM + store，不碰后端。 */
function applyThemeLocal(theme: ThemePref) {
  // 首次离开旧版本的主题时也要记住它。彩蛋另存来路，重启后仍能原路返回。
  const previous = state.theme;
  if (previous !== theme) {
    localStorage.setItem(`${THEME_KEY}:${seriesForTheme(previous).id}`, previous);
    if (previous === "fate-jeanne" || previous === "fate-jeanne-alter") {
      localStorage.setItem(`${THEME_KEY}:jeanne`, previous);
    }
    if (theme === "steins-gate" && (previous === "steins-alpha" || previous === "steins-beta")) {
      localStorage.setItem(`${THEME_KEY}:steins-origin`, previous);
    }
  }
  localStorage.setItem(THEME_KEY, theme);
  applyThemeToDom(theme);
  setState(s => {
    s.theme = theme;
    s.fateChapter = isFateTheme(theme) ? s.fateChapter ?? drawChapter(null) : null;
  });
}

export function toggleSteinsGate() {
  if (state.theme === "steins-gate") {
    setTheme(localStorage.getItem(`${THEME_KEY}:steins-origin`) === "steins-beta" ? "steins-beta" : "steins-alpha");
  } else if (state.theme === "steins-alpha" || state.theme === "steins-beta") {
    setTheme("steins-gate");
  }
}

/** 从其他角色回到双贞德时沿用上次的明暗选择。 */
export function selectJeanneDuel() {
  setTheme(localStorage.getItem(`${THEME_KEY}:jeanne`) === "fate-jeanne-alter" ? "fate-jeanne-alter" : "fate-jeanne");
}

export function selectThemeSeries(series: ThemeSeries) {
  if (seriesForTheme(state.theme).id === series.id) return;
  const token = state.settings?.relayToken;
  const saved = localStorage.getItem(`${THEME_KEY}:${series.id}`);
  if (isThemePref(saved) && seriesForTheme(saved).id === series.id && canAccessTheme(saved, token)) {
    setTheme(saved);
    return;
  }
  const available = series.themeIds.filter(theme => canAccessTheme(theme, token));
  const next = available.find(theme => isLightTheme(theme) === isLightTheme(state.theme)) ?? available[0];
  if (next) setTheme(next);
}

/** 切换并持久化界面皮肤，立即应用到 DOM */
export function setTheme(theme: ThemePref) {
  const effective: ThemePref =
    !canAccessTheme(theme, state.settings?.relayToken) ? "ink-dark" : theme;
  applyThemeLocal(effective);
  void persistThemeToBackend(effective);
}

export interface PaneThreadView {
  id: string;
  items: Item[];
  history?: DisplayHistory | null;
  plan: PlanEntry[] | null;
  proposedPlan: string | null;
  cwd: string;
  title: string;
  agentKind: AgentKind;
  model: string;
  mode: string;
  reasoningEffort: string;
  teamSkills: string[];
  roamingPeer: string | null;
  loadingThread: boolean;
  threadLoadError: string | null;
  liveUsage: LiveUsage | null;
}

/** 分屏中「非焦点但可见」列的实时会话视图；焦点列始终保留在顶层 state 上兼容既有订阅。 */
export const [paneThreads, setPaneThreads] = createStore<Record<string, PaneThreadView>>({});
const [paneExpanded, setPaneExpanded] = createStore<Record<string, Record<string, boolean>>>({});

export interface CreatedThreadPaneBridge {
  openOnHost(threadId: string): void;
  /** 在异步建会话开始前捕获本次新建应归属的目标分屏列（显式列 > 来源会话所在列 > 待建会话列 > 当前焦点列）。 */
  captureTargetColumn(explicitColumnId?: string | null, sourceThreadId?: string | null): string | null;
  /** 乐观创建占位开始：立即绑定占位 ID 到目标列并展示。 */
  onPendingThreadStarted(pendingId: string, targetColumnId: string | null): void;
  /** 真实会话创建落定：立即挂载到目标列标签栏并展开对应项目分组。 */
  onThreadCreated(
    meta: ThreadMeta,
    targetColumnId: string | null,
    options?: { pendingId?: string | null; activateColumnFocus?: boolean },
  ): void;
  /** 乐观创建失败回滚：清理占位 ID 在目标列的绑定，恢复既有标签。 */
  onPendingThreadFailed(pendingId: string): void;
}

let createdThreadPaneBridge: CreatedThreadPaneBridge | null = null;

export function registerCreatedThreadPaneBridge(bridge: CreatedThreadPaneBridge | null): void {
  createdThreadPaneBridge = bridge;
}

let pendingBotRestore: Promise<void> | null = null;

export function registerPendingBotRestore(promise: Promise<void> | null): void {
  pendingBotRestore = promise;
}

function threadMetaFromThread(t: Thread, running = false): ThreadMeta {
  return {
    id: t.id,
    title: t.title,
    cwd: t.cwd,
    agentKind: t.agentKind,
    model: t.model ?? null,
    createdAt: t.createdAt,
    updatedAt: t.updatedAt,
    running,
    ephemeral: !!t.ephemeral,
    starred: !!t.starred,
    unreadTurns: 0,
    roamingRole: t.roamingRole ?? null,
    roamingPeerName: t.roamingPeerName ?? null,
    worktree: t.worktree ?? null,
    experienceThread: t.experienceThread,
    employeeThread: t.employeeThread,
    subagent: t.subagent,
    terminalThread: t.terminalThread,
    terminalConfig: t.terminalConfig ?? null,
    agyConversationId: t.agyConversationId ?? null,
    devinSessionId: t.devinSessionId ?? null,
    codexSessionId: t.codexSessionId ?? null,
    parentThreadId: t.parentThreadId ?? null,
    stageSourceThreadId: t.stageSourceThreadId ?? null,
    teamSkills: t.teamSkills,
  };
}

/** 供多列 ChatView / Composer 使用的统一响应式视图读取器。 */
export function createThreadViewAccessor(threadId: () => string) {
  const isCurrent = () => threadId() === state.currentId;
  const bg = () => paneThreads[threadId()];
  const meta = () => state.threads.find((t) => t.id === threadId());
  return {
    id: threadId,
    isCurrent,
    items: (): Item[] => (isCurrent() ? state.items : (bg()?.items ?? [])),
    historyRevision: () => historyState(threadId())?.revision,
    olderHistoryCursor: () => historyState(threadId())?.before,
    canLoadOlderHistory: () => Boolean(historyState(threadId())?.before),
    canLoadNewerHistory: () => Boolean(historyState(threadId())?.after),
    hasPartialHistory: () => Boolean(historyState(threadId())?.before || historyState(threadId())?.after),
    plan: (): PlanEntry[] | null => (isCurrent() ? state.plan : (bg()?.plan ?? null)),
    proposedPlan: (): string | null => (isCurrent() ? state.proposedPlan : (bg()?.proposedPlan ?? null)),
    cwd: (): string => (isCurrent() ? state.cwd : (bg()?.cwd ?? meta()?.cwd ?? "")),
    title: (): string => (isCurrent() ? state.title : (bg()?.title ?? meta()?.title ?? "")),
    agentKind: (): AgentKind => (isCurrent() ? state.agentKind : (bg()?.agentKind ?? meta()?.agentKind ?? "lyra")),
    model: (): string => (isCurrent() ? state.model : (bg()?.model ?? meta()?.model ?? "")),
    mode: (): string => (isCurrent() ? state.mode : (bg()?.mode ?? "")),
    reasoningEffort: (): string => (isCurrent() ? state.reasoningEffort : (bg()?.reasoningEffort ?? "")),
    teamSkills: (): string[] => (isCurrent() ? state.teamSkills : (bg()?.teamSkills ?? meta()?.teamSkills ?? [])),
    roamingPeer: (): string | null => (isCurrent() ? state.roamingPeer : (bg()?.roamingPeer ?? null)),
    loadingThread: (): boolean => (isCurrent() ? state.loadingThread : (bg()?.loadingThread ?? false)),
    threadLoadError: (): string | null => (isCurrent() ? state.threadLoadError : (bg()?.threadLoadError ?? null)),
    liveUsage: (): LiveUsage | null => (isCurrent() ? state.liveUsage : (bg()?.liveUsage ?? null)),
  };
}

export function threadCwdOf(threadId: string | null | undefined): string {
  if (!threadId || threadId === state.currentId) return state.cwd;
  return paneThreads[threadId]?.cwd ?? state.threads.find((t) => t.id === threadId)?.cwd ?? state.cwd;
}

/**
 * 详情展开状态放在 store 而非组件本地：
 * 流式更新会重建分组对象导致组件重挂载，本地 signal 会丢失（手动展开被收起）
 */
export function isExpanded(key: number | string, fallback = false, threadId?: string | null): boolean {
  // 必须无条件读取 state.expanded[k] 来建立 Solid 响应式订阅：
  // hasOwnProperty 之类的存在性检查不会被 Solid 跟踪，首次赋值新 key 时组件不会重渲染，
  // 表现为「首次点击展不开 / 展开后收不回」。读取值后再判断 undefined 区分未设置与显式 false。
  const k = String(key);
  if (threadId && threadId !== state.currentId) {
    const v = paneExpanded[threadId]?.[k];
    return v === undefined ? fallback : !!v;
  }
  const v = state.expanded[k];
  return v === undefined ? fallback : !!v;
}

/** 会话搜索点击命中后，由 ChatView 滚到对应消息并高亮关键词。 */
export const [searchReveal, setSearchReveal] = createSignal<{ threadId: string; itemId: number; query: string } | null>(null);

export function toggleExpanded(key: number | string, value?: boolean, threadId?: string | null) {
  const k = String(key);
  if (threadId && threadId !== state.currentId) {
    setPaneExpanded(s => {
      if (!s[threadId]) s[threadId] = {};
      s[threadId][k] = value ?? !s[threadId][k];
    });
    return;
  }
  setState(s => { s.expanded[k] = value ?? !s.expanded[k]; });
}

function resetExpanded(): void {
  setState(s => { s.expanded = {}; });
}

/** 可选模型列表（来自各后端）。
 *  source 显式传入时用它（漫游用对端列表；传 null 表示对端该后端无列表 → 空）；
 *  不传则用本机全局 modelOptions。 */
export function modelChoices(
  agentKind: AgentKind = state.agentKind,
  source?: ModelOptions | null,
): ModelChoice[] {
  const opts = (source !== undefined ? source : state.modelOptions[agentKind])?.configOptions;
  if (!opts) return [];
  const model = opts.find((o) => o.id === "model");
  return (model?.options as ModelChoice[]) ?? [];
}

/** 在可选列表中解析应使用的模型。
 *  优先 preferred；明确模型即使暂不在列表也必须保留，避免异步加载时被覆盖；
 *  仅 preferred 为空时才回退上次模型 / 第一项（跳过 value="" 入口）。 */
export function resolveAvailableModel(
  agentKind: AgentKind,
  preferred: string,
  source?: ModelOptions | null,
): string {
  const choices = modelChoices(agentKind, source);
  if (choices.length === 0) return preferred;
  if (preferred && choices.some((c) => c.value === preferred)) return preferred;
  // 有明确选择但不在当前列表：保留，避免模型列表不全/中间态覆盖最近选择。
  if (preferred) return preferred;
  const previous = lastUsed.model(agentKind);
  if (previous && choices.some((c) => c.value === previous)) return previous;
  return choices.find((c) => c.value)?.value ?? choices[0]?.value ?? "";
}

/** 界面可选会话模式：仅 Build。Plan 不进选择器，只由 /plan 隐式启动；
 *  发送时由 Rust 侧把 build 翻译成各后端真实模式 id（bypass / bypassPermissions / agent …）。 */
export const UNIFIED_MODES: ModeChoice[] = [{ id: "build", name: "Build" }];

/** 可选会话模式列表（界面用）。参数保留以兼容既有调用点。 */
export function modeChoices(
  _agentKind: AgentKind = state.agentKind,
  _source?: ModelOptions | null,
): ModeChoice[] {
  return UNIFIED_MODES;
}

/** 旧模式值 → 统一模式 id。Plan 已废弃，一律归一为 Build。识别不了返回 undefined。 */
export function normalizeUnifiedMode(m?: string | null): "build" | undefined {
  if (!m) return undefined;
  if (
    ["build", "bypass", "bypassPermissions", "agent", "dontAsk", "fullAccess", "plan"].includes(
      m.toLowerCase(),
    )
  ) {
    return "build";
  }
  return undefined;
}

const modelOptionsLoading = new Set<AgentKind>();
/** Lyra 配置文件当前声明的默认模型；用于配置热更新时同步新会话页。 */
export const [lyraConfigDefaultModel, setLyraConfigDefaultModel] = createSignal("");

/** store 的对象赋值是浅合并，占位里的 pending 不会被后来的真实列表冲掉，必须显式复位。 */
function setModelOptions(agentKind: AgentKind, opts: ModelOptions | null) {
  setState(s => { s.modelOptions[agentKind] = opts && { pending: false, ...opts }; });
}

export async function ensureModelOptions(agentKind: AgentKind) {
  // Antigravity is still a terminal CLI directory, not an executable chat backend.
  if (agentKind !== "antigravity" && !isSupportedAgentKind(agentKind)) return;
  // pending 是后端「还没拉到」的占位：缓存它会让填完 API Key 后永远停在空列表，
  // 所以只有拿到真实列表才算加载完成。
  const cached = state.modelOptions[agentKind];
  if ((cached && !cached.pending) || modelOptionsLoading.has(agentKind)) return;
  modelOptionsLoading.add(agentKind);
  try {
    const opts = await api.getModelOptions(agentKind);
    setModelOptions(agentKind, opts);
    syncLyraConfigDefaultModel(agentKind, opts);
    // 选项就绪后回填友好名，供下次冷启动触发器使用
    const model = lastUsed.model(agentKind);
    const name = modelChoices(agentKind).find((c) => c.value === model)?.name;
    if (model && name) lastUsed.setModelName(agentKind, name);
  } catch {
    // 模型列表拉取失败不影响会话发送，后端仍可使用 agent 默认模型
  } finally {
    modelOptionsLoading.delete(agentKind);
  }
}

/** 仅已支持的后端可启用；未知或未迁移的后端不能执行。 */
function agentEnabled(s: Settings, k: AgentKind): boolean {
  if (k === "lyra") return s.lyraEnabled !== false;
  return false;
}

/** 设置中已启用的模型后端（按固定顺序）。
 *  启用状态是选择器是否展示后端的唯一条件；CLI 探测结果只用于设置页提示，
 *  不再隐藏后端，避免环境探测失败让用户连配置或尝试启动的入口都看不到。
 *  settings 未加载前返回空，避免组件抢先探测全部后端。 */
export function enabledAgentKinds(): AgentKind[] {
  const s = state.settings;
  if (!s) return [];
  return ALL_AGENT_KINDS.filter((k) => agentEnabled(s, k));
}

/** 场景里按顺序第一个已启用后端的模型；没有则报错提示去配置。 */
export function sceneModel(scene: SceneKey): ModelTarget {
  const enabled = enabledAgentKinds();
  const target = state.settings?.sceneModels?.[scene]?.find((t) => enabled.includes(t.agentKind));
  if (target) return target;
  const label = SCENES.find((item) => item.key === scene)?.label ?? scene;
  throw new Error(`「${label}」场景没有可用模型，请在设置 → 场景模型中配置`);
}

let refreshThreadsRequest = 0;
const [threadsLoaded, setThreadsLoaded] = createSignal(false);
export { threadsLoaded };
// 事件版本比单纯比较 running 值可靠：同一状态的重复事件也不能被旧快照覆盖。
const runningEventVersions = new Map<string, number>();
// send_prompt 先乐观置忙，后端随后才会登记 manager.running；在这段窗口内刷新
// list_threads 只能看到 false，创建线程后立即刷新时容易撞上这个竞态。
const optimisticRunningThreads = new Set<string>();

export async function refreshThreads() {
  const request = ++refreshThreadsRequest;
  // list_threads 可能与 send_prompt 并发：会话创建后会立即触发一次刷新，
  // 但后端此时还没来得及把异步 agent 任务登记为 running。记录请求开始时的
  // 事件版本，若期间已经收到 acp:turn，就不能再用这份旧快照覆盖事件结果。
  const runningVersionsBeforeRequest = new Map(runningEventVersions);
  const optimisticBeforeRequest = new Set(optimisticRunningThreads);
  const threads = await api.listThreads();
  // 多次刷新并发时，较早的响应不能覆盖较新的响应。
  if (request !== refreshThreadsRequest) return;
  // 按 id reconcile 而非整体替换：保留未变线程的对象身份，
  // 避免 <For> 重建整个列表 DOM 导致侧边栏滚动位置被重置
  setState(s => { reconcile(threads, "id")(s.threads); });
  setThreadsLoaded(true);
  // 重启后从会话文件恢复未读点：只在本地还没记过这个会话时采纳后端计数，
  // 避免刷新期间并行发出的旧快照把刚清零的未读又顶回来。
  for (const t of threads) {
    if (t.unreadTurns > 0 && state.unreadTurns[t.id] === undefined) {
      setState(s => { s.unreadTurns[t.id] = t.unreadTurns; });
    }
  }
  const running: Record<string, boolean> = {};
  for (const t of threads) {
    // 运行事件在本次请求期间到达时，以事件为准；否则使用后端快照。
    // 这样不会因「创建线程刷新」竞态把实际运行态冲回 false。
    const before = runningVersionsBeforeRequest.get(t.id) ?? 0;
    const current = runningEventVersions.get(t.id) ?? 0;
    const optimistic = optimisticRunningThreads.has(t.id);
    // 乐观位卡死的自愈：仅当该乐观位在本次 list_threads 发出前就已存在、后端快照明确未运行、
    // 且本次请求间无新运行事件时才收回——绝不误伤请求在途期间刚由队列/发送新置的乐观位。
    if (optimistic && optimisticBeforeRequest.has(t.id) && !t.running && current === before) {
      optimisticRunningThreads.delete(t.id);
    }
    running[t.id] = optimisticRunningThreads.has(t.id)
      ? true
      : current !== before
        ? !!state.running[t.id]
        : t.running;
  }
  setState(s => { Object.assign(s.running, running); });
  // 完整 transcript 只在 WebView 中保留少量 LRU 快照。旧实现会在启动和每次刷新时
  // 把所有会话补齐进 JS，运行过的长会话越多，内存与 GC 停顿越明显，最终连点击和发送都会卡。
  const ids = new Set(threads.map((thread) => thread.id));
  for (const id of threadSnapshots.keys()) {
    if (!ids.has(id)) {
      threadSnapshots.delete(id);
      staleThreadSnapshots.delete(id);
    }
  }
  for (const thread of threads) {
    const snapshot = threadSnapshots.peek(thread.id);
    if (snapshot && thread.updatedAt > snapshot.updatedAt) staleThreadSnapshots.add(thread.id);
  }
}

export async function refreshProjects() {
  const projects = await api.listProjects();
  setState(s => { s.projects = projects; });
}

// ===== Antigravity 多账号管理与一键切换 =====

export function activeAntigravityAccount(): AntigravityAccount | null {
  const snap = state.antigravityAccounts;
  if (!snap || !snap.activeAccountId) return null;
  return snap.accounts.find((a) => a.id === snap.activeAccountId) ?? null;
}

export async function refreshAntigravityAccounts(): Promise<AntigravityAccountsSnapshot | null> {
  try {
    const snap = await api.listAntigravityAccounts();
    setState(s => { s.antigravityAccounts = snap; });
    return snap;
  } catch {
    return null;
  }
}

function applyAntigravitySwitchOutcome(outcome: AntigravityAccountSwitchOutcome) {
  setState(s => {
    s.antigravityAccounts = outcome.snapshot;
    s.antigravityQuota = null;
    s.antigravityQuotaError = null;
    if (outcome.options) {
      s.modelOptions.antigravity = { pending: false, ...outcome.options };
    }
  });
  void refreshAntigravityQuota(true);
}

const ANTIGRAVITY_QUOTA_TTL_MS = 60_000;
const antigravityQuotaInFlight = new Map<string, Promise<AntigravityQuotaSnapshot | null>>();

function normalizeQuotaAccountId(accountId?: string | null): string | undefined {
  const trimmed = accountId?.trim();
  return trimmed ? trimmed : undefined;
}

export function antigravityQuotaSnapshotFor(
  accountId?: string | null,
): AntigravityQuotaSnapshot | null {
  const id = normalizeQuotaAccountId(accountId);
  if (id) {
    return (
      state.antigravityQuotaByAccount[id] ??
      (state.antigravityQuota?.accountId === id ? state.antigravityQuota : null)
    );
  }
  return state.antigravityQuota;
}

export function antigravityQuotaLoadingFor(accountId?: string | null): boolean {
  const id = normalizeQuotaAccountId(accountId);
  return id ? !!state.antigravityQuotaLoadingByAccount[id] : state.antigravityQuotaLoading;
}

export function antigravityQuotaErrorFor(accountId?: string | null): string | null {
  const id = normalizeQuotaAccountId(accountId);
  return id ? (state.antigravityQuotaErrorByAccount[id] ?? null) : state.antigravityQuotaError;
}

export async function refreshAntigravityQuota(
  force = false,
  accountId?: string | null,
): Promise<AntigravityQuotaSnapshot | null> {
  const targetId = normalizeQuotaAccountId(accountId);
  const key = targetId ?? "__active__";
  const pending = antigravityQuotaInFlight.get(key);
  if (pending) return pending;

  setState(s => {
    if (targetId) {
      s.antigravityQuotaLoadingByAccount[targetId] = true;
      if (force) s.antigravityQuotaErrorByAccount[targetId] = null;
    } else {
      s.antigravityQuotaLoading = true;
      if (force) s.antigravityQuotaError = null;
    }
  });
  const task = (async () => {
    try {
      const snap = await api.getAntigravityQuota(force, targetId);
      setState(s => {
        if (targetId) {
          s.antigravityQuotaByAccount[targetId] = snap;
          s.antigravityQuotaErrorByAccount[targetId] = null;
          if (targetId === s.antigravityAccounts?.activeAccountId) {
            s.antigravityQuota = snap;
            s.antigravityQuotaError = null;
          }
        } else {
          s.antigravityQuota = snap;
          s.antigravityQuotaError = null;
          if (snap.accountId) {
            s.antigravityQuotaByAccount[snap.accountId] = snap;
            s.antigravityQuotaErrorByAccount[snap.accountId] = null;
          }
        }
      });
      return snap;
    } catch (error) {
      const msg = error instanceof Error ? error.message : String(error);
      const errText = msg.trim() || "获取用量失败";
      setState(s => {
        if (targetId) {
          s.antigravityQuotaErrorByAccount[targetId] = errText;
        } else {
          s.antigravityQuotaError = errText;
        }
      });
      return null;
    } finally {
      antigravityQuotaInFlight.delete(key);
      setState(s => {
        if (targetId) {
          s.antigravityQuotaLoadingByAccount[targetId] = false;
        } else {
          s.antigravityQuotaLoading = false;
        }
      });
    }
  })();
  antigravityQuotaInFlight.set(key, task);
  return task;
}

export async function ensureAntigravityQuota(
  accountId?: string | null,
): Promise<AntigravityQuotaSnapshot | null> {
  const targetId = normalizeQuotaAccountId(accountId);
  const cached = antigravityQuotaSnapshotFor(targetId);
  const activeAccountId = state.antigravityAccounts?.activeAccountId ?? null;
  if (targetId) {
    if (cached && Date.now() - cached.fetchedAt < ANTIGRAVITY_QUOTA_TTL_MS) {
      return cached;
    }
  } else if (
    cached &&
    (cached.accountId ?? null) === activeAccountId &&
    Date.now() - cached.fetchedAt < ANTIGRAVITY_QUOTA_TTL_MS
  ) {
    return cached;
  }
  return refreshAntigravityQuota(false, targetId);
}

export async function switchAntigravityAccount(
  accountId: string,
): Promise<AntigravityAccountSwitchOutcome> {
  if (state.antigravityAccountBusy) {
    throw new Error("正在切换或登录 Antigravity 账号，请稍候");
  }
  setState(s => { s.antigravityAccountBusy = true; });
  try {
    const outcome = await api.switchAntigravityAccount(accountId);
    applyAntigravitySwitchOutcome(outcome);
    return outcome;
  } finally {
    setState(s => { s.antigravityAccountBusy = false; });
  }
}

export async function loginAntigravityAccount(
  targetAccountId?: string | null,
): Promise<AntigravityAccountSwitchOutcome> {
  if (state.antigravityAccountBusy) {
    throw new Error("正在切换或登录 Antigravity 账号，请稍候");
  }
  setState(s => { s.antigravityAccountBusy = true; });
  try {
    const outcome = await api.loginAntigravityAccount(targetAccountId ?? null);
    applyAntigravitySwitchOutcome(outcome);
    return outcome;
  } finally {
    setState(s => { s.antigravityAccountBusy = false; });
  }
}

export async function syncAntigravityAccount(): Promise<AntigravityAccountSwitchOutcome> {
  if (state.antigravityAccountBusy) {
    throw new Error("正在切换或登录 Antigravity 账号，请稍候");
  }
  setState(s => { s.antigravityAccountBusy = true; });
  try {
    const outcome = await api.syncAntigravityAccount();
    applyAntigravitySwitchOutcome(outcome);
    return outcome;
  } finally {
    setState(s => { s.antigravityAccountBusy = false; });
  }
}

export async function renameAntigravityAccount(
  accountId: string,
  label: string,
): Promise<AntigravityAccountsSnapshot> {
  const snap = await api.renameAntigravityAccount(accountId, label);
  setState(s => { s.antigravityAccounts = snap; });
  return snap;
}

export async function deleteAntigravityAccount(
  accountId: string,
): Promise<AntigravityAccountsSnapshot> {
  const snap = await api.deleteAntigravityAccount(accountId);
  setState(s => { s.antigravityAccounts = snap; });
  return snap;
}

export async function exportAntigravityAccounts(
  accountIds: string[],
  path: string,
): Promise<AntigravityAccountsExportResult> {
  if (!isStarlinkActive()) return api.exportAntigravityAccounts(accountIds, path);
  // Starlink：账号在目标机，文件框在本机。内容拿到后由 A 写成自己的文件。
  const { result, content } = await api.exportAntigravityAccountsContent(accountIds);
  await api.starlinkWriteLocalFile(path, utf8ToBase64(content));
  return { ...result, path };
}

export async function importAntigravityAccounts(
  path: string,
): Promise<AntigravityAccountsImportResult> {
  if (state.antigravityAccountBusy) {
    throw new Error("正在切换或登录 Antigravity 账号，请稍候");
  }
  setState(s => { s.antigravityAccountBusy = true; });
  try {
    // Starlink：文件在本机，账号在目标机；先读本机字节再交给目标机导入。
    const result = isStarlinkActive()
      ? await api.importAntigravityAccountsContent(base64ToUtf8((await api.starlinkReadLocalFile(path)).dataBase64))
      : await api.importAntigravityAccounts(path);
    setState(s => {
      s.antigravityAccounts = result.snapshot;
      if (result.activeUpdated) {
        s.antigravityQuota = null;
        s.antigravityQuotaError = null;
      }
    });
    if (result.activeUpdated) {
      void refreshAntigravityQuota(true);
    }
    return result;
  } finally {
    setState(s => { s.antigravityAccountBusy = false; });
  }
}

// ===== Codex CLI 多账号管理、实时配额与一键切换 =====

export function activeCodexAccount(): CodexAccount | null {
  const snap = state.codexAccounts;
  if (!snap || !snap.activeAccountId) return null;
  return snap.accounts.find((a) => a.id === snap.activeAccountId) ?? null;
}

export async function refreshCodexAccounts(): Promise<CodexAccountsSnapshot | null> {
  try {
    const snap = await api.listCodexAccounts();
    setState(s => { s.codexAccounts = snap; });
    return snap;
  } catch {
    return null;
  }
}

function applyCodexSwitchOutcome(outcome: CodexAccountSwitchOutcome) {
  setState(s => {
    s.codexAccounts = outcome.snapshot;
    s.codexQuota = null;
    s.codexQuotaError = null;
  });
  void refreshCodexQuota(true);
}

const CODEX_QUOTA_TTL_MS = 60_000;
const codexQuotaInFlight = new Map<string, Promise<CodexQuotaSnapshot | null>>();

export function codexQuotaSnapshotFor(
  accountId?: string | null,
): CodexQuotaSnapshot | null {
  const id = normalizeQuotaAccountId(accountId);
  if (id) {
    return (
      state.codexQuotaByAccount[id] ??
      (state.codexQuota?.accountId === id ? state.codexQuota : null)
    );
  }
  return state.codexQuota;
}

export function codexQuotaLoadingFor(accountId?: string | null): boolean {
  const id = normalizeQuotaAccountId(accountId);
  return id ? !!state.codexQuotaLoadingByAccount[id] : state.codexQuotaLoading;
}

export function codexQuotaErrorFor(accountId?: string | null): string | null {
  const id = normalizeQuotaAccountId(accountId);
  return id ? (state.codexQuotaErrorByAccount[id] ?? null) : state.codexQuotaError;
}

export async function refreshCodexQuota(
  force = false,
  accountId?: string | null,
): Promise<CodexQuotaSnapshot | null> {
  const targetId = normalizeQuotaAccountId(accountId);
  const key = targetId ?? "__active__";
  const pending = codexQuotaInFlight.get(key);
  if (pending) return pending;

  setState(s => {
    if (targetId) {
      s.codexQuotaLoadingByAccount[targetId] = true;
      if (force) s.codexQuotaErrorByAccount[targetId] = null;
    } else {
      s.codexQuotaLoading = true;
      if (force) s.codexQuotaError = null;
    }
  });
  const task = (async () => {
    try {
      const snap = await api.getCodexQuota(force, targetId);
      setState(s => {
        if (targetId) {
          s.codexQuotaByAccount[targetId] = snap;
          s.codexQuotaErrorByAccount[targetId] = null;
          if (targetId === s.codexAccounts?.activeAccountId) {
            s.codexQuota = snap;
            s.codexQuotaError = null;
          }
        } else {
          s.codexQuota = snap;
          s.codexQuotaError = null;
          if (snap.accountId) {
            s.codexQuotaByAccount[snap.accountId] = snap;
            s.codexQuotaErrorByAccount[snap.accountId] = null;
          }
        }
      });
      return snap;
    } catch (error) {
      const msg = error instanceof Error ? error.message : String(error);
      const errText = msg.trim() || "获取用量失败";
      setState(s => {
        if (targetId) {
          s.codexQuotaErrorByAccount[targetId] = errText;
        } else {
          s.codexQuotaError = errText;
        }
      });
      return null;
    } finally {
      codexQuotaInFlight.delete(key);
      setState(s => {
        if (targetId) {
          s.codexQuotaLoadingByAccount[targetId] = false;
        } else {
          s.codexQuotaLoading = false;
        }
      });
    }
  })();
  codexQuotaInFlight.set(key, task);
  return task;
}

export async function ensureCodexQuota(
  accountId?: string | null,
): Promise<CodexQuotaSnapshot | null> {
  const targetId = normalizeQuotaAccountId(accountId);
  const cached = codexQuotaSnapshotFor(targetId);
  const activeAccountId = state.codexAccounts?.activeAccountId ?? null;
  if (targetId) {
    if (cached && Date.now() - cached.fetchedAt < CODEX_QUOTA_TTL_MS) {
      return cached;
    }
  } else if (
    cached &&
    (cached.accountId ?? null) === activeAccountId &&
    Date.now() - cached.fetchedAt < CODEX_QUOTA_TTL_MS
  ) {
    return cached;
  }
  return refreshCodexQuota(false, targetId);
}

export async function switchCodexAccount(
  accountId: string,
): Promise<CodexAccountSwitchOutcome> {
  if (state.codexAccountBusy) {
    throw new Error("正在切换或登录 Codex 账号，请稍候");
  }
  setState(s => { s.codexAccountBusy = true; });
  try {
    const outcome = await api.switchCodexAccount(accountId);
    applyCodexSwitchOutcome(outcome);
    return outcome;
  } finally {
    setState(s => { s.codexAccountBusy = false; });
  }
}

export async function loginCodexAccount(
  targetAccountId?: string | null,
): Promise<CodexAccountSwitchOutcome> {
  if (state.codexAccountBusy) {
    throw new Error("正在切换或登录 Codex 账号，请稍候");
  }
  setState(s => { s.codexAccountBusy = true; });
  try {
    const outcome = await api.loginCodexAccount(targetAccountId ?? null);
    applyCodexSwitchOutcome(outcome);
    return outcome;
  } finally {
    setState(s => { s.codexAccountBusy = false; });
  }
}

export async function syncCodexAccount(): Promise<CodexAccountSwitchOutcome> {
  if (state.codexAccountBusy) {
    throw new Error("正在切换或登录 Codex 账号，请稍候");
  }
  setState(s => { s.codexAccountBusy = true; });
  try {
    const outcome = await api.syncCodexAccount();
    applyCodexSwitchOutcome(outcome);
    return outcome;
  } finally {
    setState(s => { s.codexAccountBusy = false; });
  }
}

export async function renameCodexAccount(
  accountId: string,
  label: string,
): Promise<CodexAccountsSnapshot> {
  const snap = await api.renameCodexAccount(accountId, label);
  setState(s => { s.codexAccounts = snap; });
  return snap;
}

export async function deleteCodexAccount(
  accountId: string,
): Promise<CodexAccountsSnapshot> {
  const snap = await api.deleteCodexAccount(accountId);
  setState(s => { s.codexAccounts = snap; });
  return snap;
}

export async function exportCodexAccounts(
  accountIds: string[],
  path: string,
): Promise<CodexAccountsExportResult> {
  if (!isStarlinkActive()) return api.exportCodexAccounts(accountIds, path);
  const { result, content } = await api.exportCodexAccountsContent(accountIds);
  await api.starlinkWriteLocalFile(path, utf8ToBase64(content));
  return { ...result, path };
}

export async function importCodexAccounts(
  path: string,
): Promise<CodexAccountsImportResult> {
  if (state.codexAccountBusy) {
    throw new Error("正在切换或登录 Codex 账号，请稍候");
  }
  setState(s => { s.codexAccountBusy = true; });
  try {
    const result = isStarlinkActive()
      ? await api.importCodexAccountsContent(base64ToUtf8((await api.starlinkReadLocalFile(path)).dataBase64))
      : await api.importCodexAccounts(path);
    setState(s => {
      s.codexAccounts = result.snapshot;
      if (result.activeUpdated) {
        s.codexQuota = null;
        s.codexQuotaError = null;
      }
    });
    if (result.activeUpdated) {
      void refreshCodexQuota(true);
    }
    return result;
  } finally {
    setState(s => { s.codexAccountBusy = false; });
  }
}

function normalizePeers(raw: { peers: Peer[] } | Peer[]): Peer[] {
  const arr = Array.isArray(raw) ? raw : raw?.peers;
  return Array.isArray(arr)
    ? arr.map((peer) => ({
        ...peer,
        folders: Array.isArray(peer.folders)
          ? peer.folders.filter((folder) => !isScratch(folder.path))
          : [],
      }))
    : [];
}

/** UTF-8 安全：btoa/atob 只认 latin1，直接转会把中文备注名弄乱。 */
function utf8ToBase64(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

function base64ToUtf8(encoded: string): string {
  const binary = atob(encoded);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  return new TextDecoder().decode(bytes);
}

export async function refreshRelayStatus() {
  try {
    const relay = await api.getRelayStatus();
    setState(s => { s.relay = relay; });
  } catch {
    // 中转站不可用时静默
  }
}

export async function refreshInbox() {
  try {
    const inbox = await api.getRelayInbox();
    setState(s => { s.inbox = inbox; });
  } catch {
    // 忽略
  }
}

export async function refreshRoamingFolders() {
  try {
    const folders = await api.listRoamingFolders();
    setState(s => { s.roamingFolders = folders; });
  } catch {
    // 忽略
  }
}

export function setView(view: AppStore["view"]) {
  setState(s => { s.view = view; });
}

/** 打开新会话页；若当前在会话中（或显式指定了来源分屏的会话），把工作目录与模型带给 HomeView。 */
export function openNewSession(quote = "", sourceThreadId?: string | null) {
  if (isFateTheme(state.theme)) setState(s => { s.fateChapter = drawChapter(s.fateChapter); });
  const id = sourceThreadId !== undefined ? sourceThreadId : state.currentId;
  // A Bot work tab must never seed manual model, effort, directory or delegation defaults.
  if (id && !isPendingThreadId(id) && !state.threads.find(t => t.id === id)?.personalWork) {
    inheritSessionDelegateDraft(id);
    const isCurrent = id === state.currentId;
    const pane = !isCurrent ? paneThreads[id] : undefined;
    const snap = !isCurrent ? threadSnapshots.peek(id) : undefined;
    const meta = state.threads.find((thread) => thread.id === id);
    const sourceCwd = isCurrent
      ? state.cwd
      : (pane?.cwd || snap?.cwd || meta?.cwd || "");
    const sourceTitle = isCurrent
      ? state.title
      : (pane?.title || snap?.title || meta?.title || "");
    const sourceAgentKind = isCurrent
      ? state.agentKind
      : (pane?.agentKind || snap?.agentKind || meta?.agentKind || lastUsed.agentKind());
    const sourceModel = isCurrent
      ? state.model
      : (pane?.model || snap?.model || meta?.model || lastUsed.model(sourceAgentKind));
    const sourceMode = isCurrent
      ? state.mode
      : (pane?.mode || snap?.mode || lastUsed.mode(sourceAgentKind));
    const sourceEffort = isCurrent
      ? state.reasoningEffort
      : (pane?.reasoningEffort || snap?.reasoningEffort || lastUsed.reasoningEffort(sourceAgentKind));
    const sourceRoamingPeer = isCurrent
      ? state.roamingPeer
      : (pane?.roamingPeer ?? (snap?.roamingRole === "guest" ? snap.roamingPeer ?? null : null));
    // worktree 会话的 cwd 已指向 worktree 工作目录，新会话应留在同一 worktree；
    // 只有 cwd 缺失时才回退到源仓库（后端也会按已知 worktree 目录补齐标注）。
    const cwd = sourceCwd || meta?.worktree?.repo || "";
    // 临时目录不复用：否则多次「新会话」会把互不相关的任务堆在同一个临时目录里。
    const freshScratch = isScratch(cwd);
    const agentKind = meta?.terminalThread ? lastUsed.agentKind() : sourceAgentKind;
    const terminalMenuId = meta?.terminalThread
      ? resolveTerminalMenuId(
          {
            terminalThread: meta.terminalThread,
            terminalConfig: meta.terminalConfig ?? threadSnapshots.peek(id)?.terminalConfig ?? null,
            title: meta.title || sourceTitle,
          },
          state.settings?.terminalMenuItems,
        )
      : undefined;
    const seed: PendingNewSessionSeed = {
      cwd: freshScratch ? "" : cwd,
      agentKind,
      model: meta?.terminalThread ? lastUsed.model(agentKind) : sourceModel,
      mode: meta?.terminalThread ? lastUsed.mode(agentKind) : sourceMode,
      reasoningEffort: meta?.terminalThread ? lastUsed.reasoningEffort(agentKind) : sourceEffort,
      roam: null,
      freshScratch,
      quote: quote.trim(),
      terminalMenuId,
    };
    if (meta?.roamingRole === "guest" && sourceRoamingPeer) {
      seed.roam = { peerToken: sourceRoamingPeer, folder: sourceCwd };
      seed.cwd = sourceCwd;
    }
    setState(s => { s.pendingNewSessionSeed = seed; });
  } else {
    setState(s => { s.pendingNewSessionSeed = null; });
  }
  closeThread();
  setView("home");
  setState(s => { s.homeComposerFocusAt = Date.now(); });
}

/** HomeView 挂载时取走一次继承种子。 */
export function takePendingNewSessionSeed(): PendingNewSessionSeed | null {
  const seed = state.pendingNewSessionSeed;
  if (seed) queueMicrotask(() => setState(s => { s.pendingNewSessionSeed = null; }));
  return seed;
}

/** 在线的其他人（排除自己）。漫游只能选择对方已共享（上报）的目录，不再支持手输路径；
 *  没有共享目录的队友会在下拉里提示「对方暂未共享可漫游的项目」。 */
export function roamingPeers(): Peer[] {
  const me = state.settings?.relayToken ?? "";
  return state.peers.filter((p) => p.online && p.token !== me);
}

/** 漫游：确保已拉取某对端（host）的模型/模式列表。已缓存则跳过，force 时强制刷新。
 *  对端异步回传，经 relay:peer-models 事件写入 state.peerModels[token]。 */
export function ensurePeerModels(token: string, force = false) {
  if (!token) return;
  if (!force && state.peerModels[token]) return;
  void api.requestPeerModels(token).catch(() => {
    // 对端离线/未连接时静默失败，选择器回退为空，用户可稍后重试
  });
}

/** worktree「基于分支」缓存 key：对端 token + 目录 */
export function peerBranchKey(token: string, folder: string): string {
  return `${token}:${folder}`;
}

/** 漫游：请求对端某目录的本地分支列表（worktree「基于分支」下拉）。
 *  结果经 relay:peer-branches 事件写入 state.peerBranches。总是重新请求以拿到最新分支。 */
export function ensurePeerBranches(token: string, folder: string) {
  if (!token || !folder) return;
  void api.requestPeerBranches(token, folder).catch(() => {
    // 对端离线/未连接时静默失败，下拉回退为空，用户可手填 base
  });
}

/**
 * 后台静默预加载「本群组在线队友」的漫游模型列表：presence 变化 / 重连时调用。
 * 目的是等用户真正发起漫游时，对端模型列表大概率已就绪，不必「用到再加载」而干等。
 * force=true 会强制刷新已缓存的列表（用于定期更新，保持与对端后端配置同步）。
 */
export function preloadPeerModels(force = false) {
  onFlush(() => {
    if (!state.relay.connected) return;
    const me = state.settings?.relayToken ?? "";
    for (const p of state.peers) {
      if (p.online && p.token && p.token !== me) ensurePeerModels(p.token, force);
    }
  });
}

/** 检查更新并静默下载暂存；返回给用户看的提示文案 */
export async function checkAndStageUpdate(): Promise<string> {
  const info = await api.checkUpdate();
  if (!info.hasUpdate) return "已是最新版本";
  if (info.staged) {
    setState(s => {
      if (s.update) reconcile(info)(s.update);
      else s.update = info;
    });
    return "新版本已就绪，可重启更新";
  }
  setState(s => {
    if (s.update) reconcile(info)(s.update);
    else s.update = info;
    s.updateProgress = null;
    s.updateStaging = true;
  });
  try {
    const res = await api.downloadStagedUpdate();
    if (res.ready) {
      setState(s => {
        const fellBack = s.updateProgress?.isDelta === false;
        if (s.update) {
          if (fellBack) {
            s.update.isDelta = false;
            if (info.fullSize != null) s.update.size = info.fullSize;
          }
          s.update.staged = true;
        } else {
          s.update = {
            ...info,
            ...(fellBack ? { isDelta: false, size: info.fullSize ?? info.size } : {}),
            staged: true,
          };
        }
      });
      return "新版本已下载好，可重启更新";
    }
    setState(s => { s.update = null; });
    return "已是最新版本";
  } finally {
    setState(s => { s.updateStaging = false; });
  }
}

/** 应用已下载好的更新（替换并重启） */
export async function applyStagedUpdate(openBotIds?: string[]) {
  await api.applyStagedUpdate(openBotIds);
}

let lastActivityReport = 0;
/** 活动上报节流窗口：鼠标移动等高频事件最多每 5 秒上报一次，足够后端判断空闲 */
const ACTIVITY_REPORT_MS = 5000;

/** 当前窗口所有可见分屏列正在展示的 threadId（含焦点列与非焦点列）。 */
const visiblePaneThreadIds = new Set<string>();
const paneLoadRequests = new Map<string, number>();

export function isThreadVisibleInAnyPane(threadId: string | null | undefined): boolean {
  if (!threadId) return false;
  return threadId === state.currentId || visiblePaneThreadIds.has(threadId);
}

function visibleThreadIdsForReport(primaryId: string | null = state.currentId): string[] | undefined {
  const all = new Set<string>();
  if (primaryId && !isPendingThreadId(primaryId)) all.add(primaryId);
  for (const id of visiblePaneThreadIds) {
    if (id && !isPendingThreadId(id)) all.add(id);
  }
  // 单列模式或无额外分屏时不传第二个参数，保持与既有单列调用及测试桩签名完全一致。
  if (all.size === 0) return undefined;
  if (all.size === 1 && primaryId && all.has(primaryId)) return undefined;
  return [...all];
}

function buildPaneViewFromThread(thread: Thread, loadingThread = false): PaneThreadView {
  return {
    id: thread.id,
    items: thread.items,
    history: displayHistory(thread),
    plan: (thread.plan as PlanEntry[] | null) ?? null,
    proposedPlan: recoverProposedPlan(thread),
    cwd: thread.cwd,
    title: thread.title,
    agentKind: thread.agentKind,
    model: thread.model ?? "",
    mode: thread.mode ?? "",
    reasoningEffort: thread.reasoningEffort ?? "",
    teamSkills: thread.teamSkills ?? [],
    roamingPeer: thread.roamingRole === "guest" ? thread.roamingPeer ?? null : null,
    loadingThread,
    threadLoadError: null,
    liveUsage: state.running[thread.id] ? (liveUsageByThread.get(thread.id) ?? null) : null,
  };
}

function stashCurrentStateToPane(id: string) {
  if (!id || state.currentId !== id || state.loadingThread || state.threadLoadError) return;
  const view: PaneThreadView = {
    id,
    items: snapshot(state.items),
    history: ownHistory(id,state.history),
    plan: state.plan ? snapshot(state.plan) : null,
    proposedPlan: state.proposedPlan,
    cwd: state.cwd,
    title: state.title,
    agentKind: state.agentKind,
    model: state.model,
    mode: state.mode,
    reasoningEffort: state.reasoningEffort,
    teamSkills: [...state.teamSkills],
    roamingPeer: state.roamingPeer,
    loadingThread: false,
    threadLoadError: null,
    liveUsage: state.liveUsage,
  };
  const expandedCopy = { ...snapshot(state.expanded) };
  setPaneThreads(s => { s[id] = view; });
  setPaneExpanded(s => { s[id] = expandedCopy; });
}

function savePaneThreadSnapshot(id: string) {
  const view = paneThreads[id];
  if (!view || view.loadingThread || view.threadLoadError || staleThreadSnapshots.has(id)) return;
  const base = threadSnapshots.peek(id);
  if (!base) return;
  rememberThreadSnapshot({
    ...base,
    title: view.title,
    cwd: view.cwd,
    agentKind: view.agentKind,
    model: view.model || null,
    mode: view.mode || null,
    reasoningEffort: view.reasoningEffort || null,
    teamSkills: [...view.teamSkills],
    items: snapshot(view.items),
    ...historyFields(view.history),
    plan: view.plan ? snapshot(view.plan) : null,
  });
}

async function hydrateBackgroundPaneThread(id: string, forceReload = false, resetHistory = false) {
  if (!id || isPendingThreadId(id) || id === state.currentId) return;
  const meta = state.threads.find((t) => t.id === id);
  // 终端/CLI 会话由 TerminalSessionView 自行轮询 transcript，无需拉取 Lyra items。
  if (meta?.terminalThread) return;
  const existing = paneThreads[id];
  if (existing && !existing.loadingThread && !existing.threadLoadError && !forceReload && !staleThreadSnapshots.has(id)) {
    return;
  }
  const req = (paneLoadRequests.get(id) ?? 0) + 1;
  paneLoadRequests.set(id, req);

  const cached = !forceReload ? getThreadSnapshot(id) : undefined;
  const paneStaleCache = !!cached && (cached.subagent || staleThreadSnapshots.has(id) || !!state.running[id]);
  if (cached && !paneStaleCache) {
    streamSeqByThread.delete(id);
    setPaneThreads(s => { s[id] = buildPaneViewFromThread(cached, false); });
    if (!cached.terminalThread) {
      const roamingPeer = cached.roamingRole === "guest" ? cached.roamingPeer ?? null : null;
      if (roamingPeer) ensurePeerModels(roamingPeer);
      else void ensureModelOptions(cached.agentKind);
    }
    return;
  }

  if (!existing || forceReload && (resetHistory || !existing.history?.after)) {
    setPaneThreads(s => {
      s[id] = {
        id,
        items: [],
        plan: null,
        proposedPlan: null,
        cwd: meta?.cwd ?? "",
        title: meta?.title ?? "",
        agentKind: meta?.agentKind ?? "lyra",
        model: meta?.model ?? "",
        mode: "",
        reasoningEffort: "",
        teamSkills: meta?.teamSkills ?? [],
        roamingPeer: null,
        loadingThread: true,
        threadLoadError: null,
        liveUsage: state.running[id] ? (liveUsageByThread.get(id) ?? null) : null,
      };
    });
  }

  try {
    const t = await api.getThreadView(id);
    if (paneLoadRequests.get(id) !== req || !visiblePaneThreadIds.has(id)) return;
    rememberThreadSnapshot(t);
    if (t.terminalThread) {
      setPaneThreads(s => { delete s[id]; });
      return;
    }
    if (state.currentId === id) {
      // 加载期间该列刚被聚焦：直接交接给顶层 state。
      if (state.loadingThread) showThreadSnapshot(t, false, true);
      setPaneThreads(s => { delete s[id]; });
      return;
    }
    streamSeqByThread.delete(id);
    setPaneThreads(s => {
      const prev = s[id];
      if (prev && prev.items.length > 0 && !prev.loadingThread) {
        const page = mergeHistoryTail(snapshot(prev.items), resetHistory ? null : prev.history, t.items, displayHistory(t));
        reconcile(page.items, "id")(prev.items);
        Object.assign(prev, buildPaneViewFromThread({ ...t, ...historyFields(page.history), items: prev.items }, false));
      } else {
        s[id] = buildPaneViewFromThread(t, false);
      }
    });
    const roamingPeer = t.roamingRole === "guest" ? t.roamingPeer ?? null : null;
    if (roamingPeer) ensurePeerModels(roamingPeer);
    else void ensureModelOptions(t.agentKind);
  } catch (error) {
    if (paneLoadRequests.get(id) !== req || !visiblePaneThreadIds.has(id) || state.currentId === id) return;
    const reason = (error instanceof Error ? error.message : String(error)) || "未知错误";
    setPaneThreads(s => {
      if (s[id]) {
        s[id].loadingThread = false;
        s[id].threadLoadError = reason;
      }
    });
  }
}

export function reloadPaneThread(id: string) {
  if (!id) return;
  if (id === state.currentId) {
    void openThread(id);
    return;
  }
  void hydrateBackgroundPaneThread(id, true);
}

/**
 * 同步当前窗口所有分屏列的可见会话集合：
 * - 上报给后端以同时推送多个可见列的流式事件；
 * - 为非焦点可见列加载并维护独立实时视图；
 * - 卸载已关闭/切走列的内存视图并回存 LRU 快照。
 */
export function syncVisiblePaneThreads(visibleIds: readonly string[], focusedThreadId?: string | null) {
  const next = new Set(visibleIds.filter((id) => !!id && !isPendingThreadId(id)));
  let changed = next.size !== visiblePaneThreadIds.size;
  if (!changed) {
    for (const id of next) {
      if (!visiblePaneThreadIds.has(id)) {
        changed = true;
        break;
      }
    }
  }
  const removed: string[] = [];
  for (const id of visiblePaneThreadIds) {
    if (!next.has(id)) removed.push(id);
  }
  visiblePaneThreadIds.clear();
  for (const id of next) visiblePaneThreadIds.add(id);

  if (removed.length > 0) {
    flushPendingPaneDeltas();
    for (const id of removed) {
      if (id === state.currentId) continue;
      savePaneThreadSnapshot(id);
      if (state.running[id] && threadSnapshots.has(id)) staleThreadSnapshots.add(id);
      paneLoadRequests.delete(id);
      setPaneThreads(s => { delete s[id]; });
      setPaneExpanded(s => { delete s[id]; });
    }
  }

  // 焦点列正在切往新会话（activateTab 先更新列状态再调 openThread）时，由 openThread 独占加载与
  // reportActivity，不将其误作后台分屏并发拉第二份 getThreadView 造成切入后二次重排跳动。
  const switchingFocused = !!focusedThreadId && focusedThreadId !== state.currentId;
  if (changed && !switchingFocused) reportActivity(true);

  for (const id of next) {
    if (id === state.currentId || (focusedThreadId && id === focusedThreadId)) continue;
    void hydrateBackgroundPaneThread(id);
  }
}

/**
 * 上报一次用户活动（最近操作时间 + 当前打开的会话 + 所有可见分屏列），供后端静默升级与多屏推流判定。
 * force=true 用于会话切换等关键时刻立即上报，确保后端记录的可见会话始终最新。
 */
export function reportActivity(force = false) {
  const now = Date.now();
  if (!force && now - lastActivityReport < ACTIVITY_REPORT_MS) return;
  lastActivityReport = now;
  const visible = visibleThreadIdsForReport(state.currentId);
  void (visible ? api.reportActivity(state.currentId, visible) : api.reportActivity(state.currentId)).catch(() => {
    // 上报失败仅影响静默升级判定，不打断使用
  });
}

let activityTrackingStarted = false;
/** 监听全局鼠标/键盘/滚动/聚焦等交互，节流上报活动；用户长时间无操作时后端据此判定空闲 */
function initActivityTracking() {
  if (activityTrackingStarted) return;
  activityTrackingStarted = true;
  const onActivity = () => reportActivity();
  for (const ev of ["pointerdown", "pointermove", "keydown", "wheel", "focus"]) {
    window.addEventListener(ev, onActivity, { passive: true });
  }
  reportActivity(true);
}

/** 漫游：在某个在线用户的目录上新建会话并打开 */
export async function createRoamingThread(
  peer: Peer,
  folder: string,
  agentKind: AgentKind,
  model: string,
  mode: string,
  firstPrompt = "",
  worktree = false,
  worktreeBranch = "",
  worktreeBase = "",
  targetColumnId?: string | null,
  botLink?: SessionLink,
  background = false,
): Promise<string> {
  if (!isSupportedAgentKind(agentKind)) throw new Error(`不支持的后端：${agentKind || "未指定"}，迁移未完成`);
  const submittedChapter = state.fateChapter;
  const resolvedTargetColumnId = createdThreadPaneBridge?.captureTargetColumn(targetColumnId) ?? null;
  const initialCurrentId = state.currentId;
  const t = await api.createRoamingThread(
    peer.token,
    peer.name,
    folder,
    agentKind,
    model || null,
    mode || null,
    firstPrompt.trim() || null,
    worktree,
    worktreeBranch.trim() || null,
    worktreeBase.trim() || null,
    botLink,
  );
  rememberThreadSnapshot(t);
  if (submittedChapter != null) rememberChapter(t.id, submittedChapter);
  const meta = threadMetaFromThread(t, false);
  const stayFocused = !background && state.currentId === initialCurrentId;
  if (stayFocused) {
    ++openThreadRequest;
    flush(() => {
      setState(s => {
        if (!s.threads.some(item => item.id === t.id)) {
          s.threads.unshift(meta);
        }
        Object.assign(s, {
          expanded: {},
          view: "home",
          currentId: t.id,
          items: t.items,
          plan: (t.plan as PlanEntry[] | null) ?? null,
          proposedPlan: null,
          cwd: t.cwd,
          title: t.title,
          agentKind: t.agentKind,
          model: t.model ?? "",
          mode: t.mode ?? "",
          reasoningEffort: t.reasoningEffort ?? "",
          teamSkills: t.teamSkills ?? [],
          roamingPeer: peer.token,
          loadingThread: false,
          threadLoadError: null,
        });
        s.running[t.id] = false;
      });
      createdThreadPaneBridge?.onThreadCreated(meta, resolvedTargetColumnId, {
        activateColumnFocus: true,
      });
    });
  } else {
    flush(() => {
      setState(s => {
        if (!s.threads.some(item => item.id === t.id)) {
          s.threads.unshift(meta);
        }
        s.running[t.id] = false;
      });
      setPaneThreads(s => { s[t.id] = { ...buildPaneViewFromThread(t, false), roamingPeer: peer.token }; });
      createdThreadPaneBridge?.onThreadCreated(meta, resolvedTargetColumnId, {
        activateColumnFocus: false,
      });
    });
  }
  reportActivity(true);
  void refreshThreads();
  void ensureModelOptions(t.agentKind);
  ensurePeerModels(peer.token);
  return t.id;
}

/** host：应答一条漫游请求（接受/拒绝），无论成败都从队列移除 */
export async function respondRoamRequest(
  reqId: string,
  accept: boolean,
  changes: Parameters<typeof api.respondRoamRequest>[2],
) {
  try {
    await api.respondRoamRequest(reqId, accept, changes);
  } finally {
    setState(s => { s.incomingRoams = s.incomingRoams.filter(r => r.reqId !== reqId); });
  }
}

// 覆盖典型 /stage 链（源会话 + 多个 stage 节点）来回切换，避免快照互相挤出后
// 每次切换都退化成 getThread 全量拉取整条 transcript。items 是 unwrap 浅引用，
// 单条快照内存开销可控，上限取 8 而非无上限。
const THREAD_SNAPSHOT_LIMIT = 8;
const threadSnapshots = new LruMap<string, Thread>(THREAD_SNAPSHOT_LIMIT);
const staleThreadSnapshots = new Set<string>();
/** 运行中各会话最近一次实时用量；切换会话时恢复，避免等待下一次 usage 事件。 */
const liveUsageByThread = new Map<string, LiveUsage>();

function rememberThreadSnapshot(thread: Thread) {
  const evicted = threadSnapshots.set(thread.id, thread, state.currentId ?? undefined);
  staleThreadSnapshots.delete(thread.id);
  for (const id of evicted) staleThreadSnapshots.delete(id);
}

function getThreadSnapshot(id: string): Thread | undefined {
  return threadSnapshots.get(id);
}

/** 会话元数据被外部改动（另一窗口/另一台机器）：只原地补缓存快照，不回写后端，也不清除过期标记。 */
function patchThreadSnapshotMeta(
  id: string,
  patch: {
    cwd?: string;
    mode?: string;
    reasoningEffort?: string;
    unreadTurns?: number;
    teamSkills?: string[];
  },
) {
  const cached = threadSnapshots.peek(id);
  if (cached) {
    const next: Thread = { ...cached };
    let changed = false;
    if (patch.cwd !== undefined) { next.cwd = patch.cwd; changed = true; }
    if (patch.mode !== undefined) { next.mode = patch.mode; changed = true; }
    if (patch.reasoningEffort !== undefined) { next.reasoningEffort = patch.reasoningEffort; changed = true; }
    if (patch.teamSkills !== undefined) { next.teamSkills = patch.teamSkills; changed = true; }
    if (changed) threadSnapshots.replace(id, next);
  }
  if (patch.unreadTurns !== undefined) setState(s => {
    const target = s.threads.find((thread) => thread.id === id);
    if (target) target.unreadTurns = patch.unreadTurns!;
  });
}

function rememberCurrentThreadSnapshot() {
  const id = state.currentId;
  if (!id || state.loadingThread || state.threadLoadError || staleThreadSnapshots.has(id)) return;
  const thread = threadSnapshots.peek(id);
  if (!thread) return;
  rememberThreadSnapshot({
    ...thread,
    title: state.title,
    cwd: state.cwd,
    agentKind: state.agentKind,
    model: state.model || null,
    mode: state.mode || null,
    reasoningEffort: state.reasoningEffort || null,
    teamSkills: [...state.teamSkills],
    // snapshot 保留未修改子树的身份，避免切换时深拷贝整段 transcript。
    items: snapshot(state.items),
    ...historyFields(ownHistory(id,state.history)),
    plan: state.plan ? snapshot(state.plan) : null,
  });
}

function showThreadSnapshot(thread: Thread, loadingThread: boolean, reconcileItems = false, resetHistory = false, previousWindow?: Thread) {
  // 快照即权威：序号基线重置，否则恢复推流后的第一条会被误判为跳号。
  streamSeqByThread.delete(thread.id);
  flush(() => setState(s => {
    // The loading shell has deliberately cleared its items. Recover the *target's* previous
    // indexed window only after the host confirms its revision. The authoritative tail wins
    // on overlap; different IDs/revisions, gaps and explicit "latest" never bridge histories.
    const active = state.currentId === thread.id ? ownHistory(thread.id,state.history) : null;
    const saved = !active && previousWindow?.id === thread.id ? previousWindow : undefined;
    const prior = active ?? (saved && displayHistory(saved));
    const anchor = saved && chatReadingPositions.get(saved.id);
    const page = mergeHistoryTail(active ? snapshot(state.items) : (saved?.items ?? []),
      resetHistory ? null : prior, thread.items, displayHistory(thread),
      anchor && anchor.historyRevision === prior?.revision ? anchor.itemId : undefined);
    if (reconcileItems) reconcile(page.items, "id")(s.items);
    else s.items = page.items;
    s.history = page.history;
    Object.assign(s, {
      currentId: thread.id,
      plan: (thread.plan as PlanEntry[] | null) ?? null,
      proposedPlan: recoverProposedPlan(thread),
      cwd: thread.cwd,
      title: thread.title,
      agentKind: thread.agentKind,
      model: thread.model ?? "",
      mode: thread.mode ?? "",
      reasoningEffort: thread.reasoningEffort ?? "",
      teamSkills: thread.teamSkills ?? [],
      roamingPeer: thread.roamingRole === "guest" ? thread.roamingPeer ?? null : null,
      loadingThread,
      threadLoadError: null,
      // 会话交接之后的同步读取必须看到新快照。
      liveUsage: s.running[thread.id] ? (liveUsageByThread.get(thread.id) ?? null) : null,
    });
  }));
}

/** Plan 模式且已结束的会话：从最后一轮助手正文恢复「实施此计划」按钮 */
function recoverProposedPlan(_thread: Thread): string | null {
  // Plan 模式已废弃；proposed plan 仅在当轮流式 proposed_plan 事件中展示。
  return null;
}

let openThreadRequest = 0;
let snapshotToolUpdates: {
  threadId: string; items: Map<number, Item>; presentations: Map<string, Item>; deltaVersions: Map<number, number>; removed: Set<number>; version: number;
} | undefined;

/** 切换会话耗时自测：仅在总耗时超阈值时写一行 agent 日志，release 包也能定位卡点。 */
let switchTraceStart = 0;
/** 用户在会话行上按下指针的瞬间（早于 click/openThread），用于暴露"点击→开始切换"盲区。 */
let switchPointerDownAt = 0;
export function markThreadSwitchPointerDown() {
  switchPointerDownAt = performance.now();
}
export function markThreadSwitchStart() {
  switchTraceStart = performance.now();
  // 点击/按下 到 openThread 真正开始执行之间的等待（主线程被占时点击看似没反应）。
  if (switchPointerDownAt) {
    const wait = Math.round(switchTraceStart - switchPointerDownAt);
    switchPointerDownAt = 0;
    if (wait >= 150) {
      setState(s => { s.logs.push(`[切换卡顿] 点击→开始切换 等待 ${wait}ms（主线程被占）`); });
    }
  }
}
function traceThreadSwitch(id: string, phase: string) {
  if (!switchTraceStart) return;
  const ms = Math.round(performance.now() - switchTraceStart);
  if (ms < 150) return; // 150ms 内不算卡，不刷日志
  setState(s => { s.logs.push(`[切换卡顿] ${phase} +${ms}ms (会话 ${id.slice(0, 8)})`); });
}
/** 布局落地后收尾：写一行总耗时并清零，避免后续无关操作重复打点。 */
export function traceThreadSwitchLayoutDone(threadId: string | null, groupCount: number) {
  if (!switchTraceStart || !threadId) return;
  const ms = Math.round(performance.now() - switchTraceStart);
  switchTraceStart = 0;
  if (ms < 150) return;
  setState(s => { s.logs.push(`[切换卡顿] 布局+绘制落地 总${ms}ms (${groupCount} 组, 会话 ${threadId.slice(0, 8)})`); });
}

/**
 * 未读点原本只活在前端内存里，重启后后台跑完但未回看的会话会被抹平；
 * 因此每次计数变化都写回会话文件，启动时由 refreshThreads 从后端快照恢复。
 */
export function setUnreadTurns(id: string, count: number) {
  setState(s => { s.unreadTurns[id] = count; });
  void api.setThreadUnread(id, count).catch(() => {
    // 落盘失败只丢跨重启持久化，本次窗口内的未读点仍按内存状态展示。
  });
}

/** promptQueue 镜像过来的队列占位；内容不变时不写，避免任务链 memo 空转。 */
export function setPromptQueuedThreads(ids: ReadonlySet<string>) {
  const cur = state.promptQueued;
  if (Object.keys(cur).length === ids.size && [...ids].every((id) => cur[id])) return;
  const next: Record<string, boolean> = {};
  for (const id of ids) next[id] = true;
  // Solid 的对象 setter 默认合并；必须删除旧 key，否则清空/挂起队列后仍被视为待发。
  setState(s => { reconcile(next)(s.promptQueued); });
}

const historyLoads = new Map<string, Promise<void>>();

/** Hydrate display placeholders without letting an old request overwrite live updates or a new branch. */
export async function ensureHistoryItems(ids?: number[], targetThreadId?: string) {
  const id = targetThreadId ?? state.currentId;
  if (!id) return;
  const isCurrentTarget = id === state.currentId;
  if (!isCurrentTarget && !paneThreads[id]) return;
  const request = isCurrentTarget ? openThreadRequest : (paneLoadRequests.get(id) ?? 0);
  const wanted = ids ? new Set(ids) : undefined;
  const sourceItems = isCurrentTarget ? snapshot(state.items) : snapshot(paneThreads[id]!.items);
  const deferred = sourceItems.filter(item => item.deferred && (!wanted || wanted.has(item.id)));
  for (let offset = 0; offset < deferred.length; offset += 256) {
    if (isCurrentTarget ? (state.currentId !== id || request !== openThreadRequest) : (!paneThreads[id] || (paneLoadRequests.get(id) ?? 0) !== request)) {
      return;
    }
    const page = deferred.slice(offset, offset + 256);
    const key = `${id}:${request}:${page.map(item => item.id).join(",")}`;
    let pending = historyLoads.get(key);
    if (!pending) {
      pending = (async () => {
        const loaded = await api.getThreadItems(id, page.map(item => item.id));
        const stillCurrent = id === state.currentId;
        if (isCurrentTarget ? (!stillCurrent || request !== openThreadRequest) : (!paneThreads[id] && !stillCurrent)) return;
        const originals = new Map(page.map(item => [item.id, item]));
        const found = new Set(loaded.map(item => item.id));
        if (page.some(item => !found.has(item.id))) {
          // History was truncated/restored while the page was in flight.
          staleThreadSnapshots.add(id);
          if (stillCurrent) await openThread(id);
          else await hydrateBackgroundPaneThread(id, true);
          return;
        }
        flush(() => {
          const current = stillCurrent ? snapshot(state.items) : snapshot(paneThreads[id]!.items);
          const positions = new Map(current.map((item, index) => [item.id, index]));
          const replacements = new Map<number, Item>();
          for (const item of loaded) {
            const index = positions.get(item.id);
            const original = originals.get(item.id);
            if (
              index == null ||
              !original ||
              !current[index].deferred ||
              current[index].type !== original.type ||
              current[index].ts !== original.ts
            ) {
              continue;
            }
            replacements.set(item.id, item);
          }
          // Replace identity so closed group caches/layouts invalidate, too.
          if (replacements.size) {
            if (stillCurrent) {
              setState(s => { s.items = current.map(item => replacements.get(item.id) ?? item); });
            } else if (paneThreads[id]) {
              setPaneThreads(s => { if (s[id]) s[id].items = current.map(item => replacements.get(item.id) ?? item); });
            }
          }
        });
        if (stillCurrent) rememberCurrentThreadSnapshot();
        else savePaneThreadSnapshot(id);
      })().finally(() => historyLoads.delete(key));
      historyLoads.set(key, pending);
    }
    await pending;
    // Large explicit reads (timeline preview/artifact browser) yield between IPC pages.
    if (offset + 256 < deferred.length) await new Promise<void>(resolve => setTimeout(resolve, 0));
  }
}

export async function openThread(id: string, options?: { viewOnly?: boolean; refreshVisible?: boolean; resetHistory?: boolean }) {
  // Passive restores and transport updates must never reopen a closed tab.
  if (!options?.viewOnly && state.currentId !== id && hostWindowTabs()) createdThreadPaneBridge?.openOnHost(id);
  if (!options?.viewOnly && typeof prestartTerminalThread === "function") {
    const openingMeta = state.threads.find((thread) => thread.id === id);
    if (openingMeta?.terminalThread) prestartTerminalThread(openingMeta);
  }
  if (state.unreadTurns[id]) setUnreadTurns(id, 0);
  const switching = state.currentId !== id;
  // A same-target reconnect refreshes the view already on screen. Never repaint its older
  // cache entry or reset the reader's folds while the authoritative Host reply is in flight.
  const refreshVisible = !!options?.refreshVisible && !switching && !state.loadingThread && !state.threadLoadError;
  const request = ++openThreadRequest;
  const previousId = state.currentId;
  if (switching && !switchTraceStart) markThreadSwitchStart();
  flushPendingStreamUpdates();
  flushPendingPaneDeltas();

  // 分屏场景：若要切换的会话已经在另一列实时渲染，直接做无闪烁交接（零清屏、零丢流）。
  const promotedPane = switching ? paneThreads[id] : undefined;
  const canPromotePane = !!(promotedPane && !promotedPane.loadingThread && !promotedPane.threadLoadError);
  const keepPreviousLive = !!(
    switching &&
    previousId &&
    (visiblePaneThreadIds.has(previousId) || isPendingThreadId(previousId))
  );

  if (switching) {
    rememberCurrentThreadSnapshot();
    if (keepPreviousLive) {
      stashCurrentStateToPane(previousId!);
    } else if (previousId && state.running[previousId] && threadSnapshots.has(previousId)) {
      staleThreadSnapshots.add(previousId);
    }
  }

  if (canPromotePane && promotedPane) {
    const restoredExpanded = paneExpanded[id] ? { ...snapshot(paneExpanded[id]) } : {};
    const promotedItems = snapshot(promotedPane.items);
    const promotedHistory = promotedPane.history ?? null;
    const promotedPlan = promotedPane.plan ? snapshot(promotedPane.plan) : null;
    const promotedMeta = {
      proposedPlan: promotedPane.proposedPlan,
      cwd: promotedPane.cwd,
      title: promotedPane.title,
      agentKind: promotedPane.agentKind,
      model: promotedPane.model,
      mode: promotedPane.mode,
      reasoningEffort: promotedPane.reasoningEffort,
      teamSkills: [...promotedPane.teamSkills],
      roamingPeer: promotedPane.roamingPeer,
      liveUsage: state.running[id] ? (liveUsageByThread.get(id) ?? promotedPane.liveUsage) : null,
    };
    discardPendingStreamUpdates();
    flush(() => {
      setState(s => {
        s.expanded = restoredExpanded;
        s.items = promotedItems;
        s.history = promotedHistory;
        Object.assign(s, {
          currentId: id,
          plan: promotedPlan,
          proposedPlan: promotedMeta.proposedPlan,
          cwd: promotedMeta.cwd,
          title: promotedMeta.title,
          agentKind: promotedMeta.agentKind,
          model: promotedMeta.model,
          mode: promotedMeta.mode,
          reasoningEffort: promotedMeta.reasoningEffort,
          teamSkills: promotedMeta.teamSkills,
          roamingPeer: promotedMeta.roamingPeer,
          loadingThread: false,
          threadLoadError: null,
          liveUsage: promotedMeta.liveUsage,
        });
      });
      setPaneThreads(s => { delete s[id]; });
      setPaneExpanded(s => { delete s[id]; });
    });
    const visible = visibleThreadIdsForReport(id);
    await (visible ? api.reportActivity(id, visible) : api.reportActivity(id)).catch(() => {});
    lastActivityReport = Date.now();
    if (request !== openThreadRequest || state.currentId !== id) return;
    if (lostStreamOps.has(id)) {
      void resyncFinishedTurn(id);
    }
    return;
  }

  // 分屏场景下的终端/CLI 会话由 TerminalSessionView 独立加载轮次，不经 paneThreads 缓存；
  // 焦点切入已挂载的终端列时保留其 paneExpanded，避免 resetExpanded 折叠已展开的过程卡片导致上方滚动条跳动。
  const switchingTerminalMeta = switching ? state.threads.find((thread) => thread.id === id) : undefined;
  if (switching && switchingTerminalMeta?.terminalThread && visiblePaneThreadIds.has(id)) {
    const restoredExpanded = paneExpanded[id] ? { ...snapshot(paneExpanded[id]) } : {};
    discardPendingStreamUpdates();
    flush(() => {
      setState(s => {
        s.expanded = restoredExpanded;
        s.items = [];
        s.history = null;
        Object.assign(s, {
          currentId: id,
          plan: null,
          proposedPlan: null,
          cwd: switchingTerminalMeta.cwd ?? "",
          title: switchingTerminalMeta.title ?? "",
          agentKind: switchingTerminalMeta.agentKind ?? "",
          model: switchingTerminalMeta.model ?? "",
          mode: "",
          reasoningEffort: "",
          teamSkills: switchingTerminalMeta.teamSkills ?? [],
          roamingPeer: null,
          loadingThread: false,
          threadLoadError: null,
          liveUsage: null,
        });
      });
      setPaneExpanded(s => { delete s[id]; });
    });
    const visible = visibleThreadIdsForReport(id);
    await (visible ? api.reportActivity(id, visible) : api.reportActivity(id)).catch(() => {});
    lastActivityReport = Date.now();
    return;
  }

  const cached = getThreadSnapshot(id);
  // 后台刚进入运行态（含乐观发消息尚未收到 acp:turn 的空档）的缓存必须视为过期，避免复用旧/空快照。
  if (switching && cached && state.running[id]) {
    staleThreadSnapshots.add(id);
  }
  // 已知过期的缓存（离开时还在跑、分身、后端已更新）不先上屏：旧尾巴会先画一帧，
  // 权威快照到达后再被替换，消息区就在原地上下跳一下。与冷启动一样等一次快照再落定。
  const staleCache = !!cached && (cached.subagent || staleThreadSnapshots.has(id));
  const commitSnapshot = (thread: Thread, loadingThread: boolean, reconcileItems = false) => {
    discardPendingStreamUpdates();
    flush(() => {
      resetExpanded();
      showThreadSnapshot(thread, loadingThread, reconcileItems, options?.resetHistory);
    });
  };

  // 缓存未命中也要在本次同步调用内切走旧 transcript；否则 await IPC 期间
  // currentId/items 仍指向旧会话，会话记录会再绘制一帧旧内容后才换新。
  if (switching && (!cached || staleCache)) {
    const meta = state.threads.find((thread) => thread.id === id);
    discardPendingStreamUpdates();
    flush(() => {
      resetExpanded();
      setState(s => { Object.assign(s, {
        currentId: id,
        items: [],
        history: null,
        plan: null,
        proposedPlan: null,
        cwd: meta?.cwd ?? "",
        title: meta?.title ?? "",
        agentKind: meta?.agentKind ?? "",
        model: meta?.model ?? "",
        mode: "",
        reasoningEffort: "",
        teamSkills: meta?.teamSkills ?? [],
        roamingPeer: null,
        loadingThread: true,
        threadLoadError: null,
        liveUsage: s.running[id] ? (liveUsageByThread.get(id) ?? null) : null,
      }); });
    });
  } else if (!switching && state.threadLoadError) {
    setState(s => {
      s.threadLoadError = null;
      if (!s.items.length) s.loadingThread = true;
    });
  }

  // 内存命中时立即完成切换；后面的后端内存快照只做静默校准，不进入加载态。
  if (cached && !staleCache && !refreshVisible) {
    commitSnapshot(cached, false);
    if (request !== openThreadRequest || state.currentId !== id) return;
  }

  const toolUpdates = { threadId: id, items: new Map<number, Item>(), presentations: new Map<string, Item>(), deltaVersions: new Map<number, number>(), removed: new Set<number>(), version: 0 };
  snapshotToolUpdates = toolUpdates;
  let loaded = false;
  try {
    // 先接通前台推流再取快照，避免工具在快照之后、active_thread 切换之前完成而漏报。
    // 缓存仍在 await 前显示；只让后台校准等待这次交接。
    const visible = visibleThreadIdsForReport(id);
    await (visible ? api.reportActivity(id, visible) : api.reportActivity(id));
    traceThreadSwitch(id, "reportActivity 返回");
    lastActivityReport = Date.now();
    if (request !== openThreadRequest) return;
    // 空闲子 Agent 仍可收到排队消息/关闭日志，不一定伴随新轮次使缓存失效。
    // 已经按 staleCache 清屏进入加载态时，绝不能因等待期间的元数据事件中途跳过 getThreadView。
    if (cached && switching && !staleCache && !cached.subagent && !staleThreadSnapshots.has(id)) {
      if (!cached.terminalThread) {
        const agentKind = cached.agentKind;
        const roamingPeer = cached.roamingRole === "guest" ? cached.roamingPeer ?? null : null;
        if (roamingPeer) ensurePeerModels(roamingPeer);
        else void ensureModelOptions(agentKind);
      }
      return;
    }
    const t = await api.getThreadView(id);
    traceThreadSwitch(id, "getThread(IPC) 返回");
    if (request !== openThreadRequest) return;
    rememberThreadSnapshot(t);
    if (state.currentId !== id) return;
    const agentKind = t.agentKind;
    if (cached || refreshVisible || (!state.loadingThread && state.items.length > 0)) {
      showThreadSnapshot(t, false, true, options?.resetHistory, switching && staleCache ? cached : undefined);
    } else {
      commitSnapshot(t, false);
      if (request !== openThreadRequest || state.currentId !== id) return;
    }
    loaded = true;
    // IPC 返回途中收到的终态可能比快照更新，冷加载不能丢，暖加载不能被旧快照覆盖。
    flush(() => {
      for (const item of toolUpdates.items.values()) applyOp({ t: "upsert", item });
      for (const itemId of toolUpdates.removed) applyOp({ t: "remove", itemId });
      for (const item of toolUpdates.presentations.values()) applyOp({ t: "upsert", item, presentationOnly: true });
    });
    // Image projection can outlast multiple streaming events. Deltas have no backend
    // cursor, so fetch authoritative items and only commit a page if no newer delta
    // arrived during that read. Never concatenate possibly already-included deltas.
    while (toolUpdates.deltaVersions.size && request === openThreadRequest && state.currentId === id && !historyState(id)?.after) {
      const versions = new Map([...toolUpdates.deltaVersions].slice(0, 256));
      const items = await api.getThreadItems(id, [...versions.keys()]);
      if (request !== openThreadRequest || state.currentId !== id) return;
      const byId = new Map(items.map(item => [item.id, item]));
      flush(() => {
        for (const [itemId, version] of versions) {
          if (toolUpdates.deltaVersions.get(itemId) !== version) continue;
          toolUpdates.deltaVersions.delete(itemId);
          const item = byId.get(itemId);
          applyOp(item ? { t: "upsert", item } : { t: "remove", itemId });
        }
      });
    }
    if (!t.terminalThread) {
      const roamingPeer = t.roamingRole === "guest" ? t.roamingPeer ?? null : null;
      if (roamingPeer) ensurePeerModels(roamingPeer);
      else void ensureModelOptions(agentKind);
    }
  } catch (error) {
    if (request !== openThreadRequest) return;
    if (threadSnapshots.has(id)) staleThreadSnapshots.add(id);
    const reason = (error instanceof Error ? error.message : String(error)) || "未知错误";
    console.error("Open thread failed", id, error);
    if (state.currentId === id) {
      setState(s => {
        s.loadingThread = false;
        if (!loaded) s.threadLoadError = reason;
      });
    }
    if (!loaded) {
      showToast(`加载会话失败：${reason}`, 5000, {
        label: "重试",
        onClick: () => { void openThread(id); },
      });
    }
  } finally {
    if (snapshotToolUpdates === toolUpdates) snapshotToolUpdates = undefined;
  }
}

export function closeThread() {
  const previousId = state.currentId;
  ++openThreadRequest;
  flushPendingStreamUpdates();
  rememberCurrentThreadSnapshot();
  if (previousId && visiblePaneThreadIds.has(previousId)) {
    stashCurrentStateToPane(previousId);
  } else if (previousId && state.running[previousId] && threadSnapshots.has(previousId)) {
    staleThreadSnapshots.add(previousId);
  }
  discardPendingStreamUpdates();
  resetExpanded();
  const agentKind = lastUsed.agentKind();
  flush(() => setState(s => { Object.assign(s, {
    currentId: null,
    items: [],
    plan: null,
    proposedPlan: null,
    cwd: "",
    title: "",
    agentKind,
    model: lastUsed.model(agentKind),
    mode: lastUsed.mode(agentKind),
    reasoningEffort: lastUsed.reasoningEffort(agentKind),
    teamSkills: [],
    roamingPeer: null,
    loadingThread: false,
    threadLoadError: null,
    liveUsage: null,
  }); }));
  reportActivity(true);
}

export async function createThread(
  cwd: string,
  agentKind: AgentKind,
  model: string,
  mode: string,
  reasoningEffort: string,
  ephemeral = false,
  worktree = false,
  worktreeBranch = "",
  worktreeBase = "",
  worktreePrompt?: PromptDraft,
  delegateDraft?: SessionDelegateDraft | null,
  targetColumnId?: string | null,
  botLink?: SessionLink,
  background = false,
): Promise<string> {
  if (!isSupportedAgentKind(agentKind)) throw new Error(`不支持的后端：${agentKind || "未指定"}，迁移未完成`);
  const submittedChapter = state.fateChapter;
  const resolvedTargetColumnId = createdThreadPaneBridge?.captureTargetColumn(targetColumnId) ?? null;
  const initialCurrentId = state.currentId;
  let t: Thread;
  try {
    t = await api.createThread(
      cwd,
      agentKind,
      model || null,
      mode || null,
      reasoningEffort || null,
      ephemeral,
      worktree,
      worktreeBranch.trim() || null,
      worktreeBase.trim() || null,
      null,
      botLink,
    );
  } catch (err) {
    if (!botLink && delegateDraft) restoreNewSessionDelegateDraftIfEmpty(delegateDraft);
    throw err;
  }
  rememberThreadSnapshot(t);
  if (submittedChapter != null) rememberChapter(t.id, submittedChapter);
  if (!botLink) void applyPendingPreset(t.id);
  if (delegateDraft?.enabled && delegateDraft.targets.length > 0) {
    try {
      await applyDelegateDraftToThread(t.id, delegateDraft);
    } catch (err) {
      if (botLink) throw err;
      showToast(`应用指挥会话配置失败：${err instanceof Error ? err.message : String(err)}`);
    }
  }
  const storedAgentKind = t.agentKind;
  if (!botLink) lastUsed.setMode(storedAgentKind, t.mode ?? "");
  if (!botLink) lastUsed.setReasoningEffort(storedAgentKind, t.reasoningEffort ?? "");
  const meta = threadMetaFromThread(t, false);
  const stayFocused = !background && state.currentId === initialCurrentId;
  if (stayFocused) {
    ++openThreadRequest;
    flush(() => {
      setState(s => {
        if (Array.isArray(s.threads) && !s.threads.some(item => item.id === t.id)) {
          s.threads.unshift(meta);
        }
        Object.assign(s, {
          expanded: {},
          view: "home",
          currentId: t.id,
          items: t.items,
          plan: (t.plan as PlanEntry[] | null) ?? null,
          proposedPlan: null,
          cwd: t.cwd,
          title: t.title,
          agentKind: storedAgentKind,
          model: t.model ?? "",
          mode: t.mode ?? "",
          reasoningEffort: t.reasoningEffort ?? "",
          teamSkills: t.teamSkills ?? [],
          loadingThread: false,
          threadLoadError: null,
        });
        s.running[t.id] = false;
      });
      createdThreadPaneBridge?.onThreadCreated(meta, resolvedTargetColumnId, {
        activateColumnFocus: true,
      });
    });
  } else {
    flush(() => {
      setState(s => {
        if (Array.isArray(s.threads) && !s.threads.some(item => item.id === t.id)) {
          s.threads.unshift(meta);
        }
        s.running[t.id] = false;
      });
      setPaneThreads(s => { s[t.id] = buildPaneViewFromThread(t, false); });
      if (!background) {
        createdThreadPaneBridge?.onThreadCreated(meta, resolvedTargetColumnId, {
          activateColumnFocus: false,
        });
      }
    });
  }
  reportActivity(true);
  void refreshThreads();
  void refreshProjects();
  void ensureModelOptions(storedAgentKind);
  if (worktreePrompt) {
    // 只看创建结果：后台建树失败也会清除标记，但不能因此把首条提示词发到源仓库。
    const { text, images, displayText, hiddenContext } = worktreePrompt;
    if (t.worktree) stashWorktreePrompt(t.id, text, images);
    else await sendPromptTo(t.id, text, images, { displayText, hiddenContext });
  }
  return t.id;
}

export async function createTerminalThread(
  cwd: string,
  preset?: TerminalMenuItem,
  draft?: PromptDraft,
  delegateDraft?: SessionDelegateDraft | null,
  targetColumnId?: string | null,
  botLink?: SessionLink,
  background = false,
): Promise<string> {
  const resolvedTargetColumnId = createdThreadPaneBridge?.captureTargetColumn(targetColumnId) ?? null;
  const initialCurrentId = state.currentId;
  const initialTarget = typeof hostWindowTarget === "function" ? hostWindowTarget() : "";
  const isAgy = preset?.mode === "antigravity";
  const isDevin = preset?.mode === "devin";
  const isCodex = preset?.mode === "codex";
  const isCli = isAgy || isDevin || isCodex;
  const supportsDelegate = isAgy || isCodex;
  const terminalConfig: TerminalSessionConfig | null = !preset ? null : isAgy ? {
    menuItemId: preset.id,
    mode: "antigravity",
    bypassPermissions: preset.bypassPermissions !== false,
    model: (preset.model ?? "").trim(),
    agyAccountId: preset.agyAccountId?.trim() || undefined,
    unlockRegion: preset.unlockRegion === true ? true : undefined,
    initCommand: "",
    shell: "",
    args: [],
  } : isDevin ? {
    menuItemId: preset.id,
    mode: "devin",
    bypassPermissions: preset.bypassPermissions !== false,
    model: (preset.model ?? "").trim(),
    initCommand: "",
    shell: "",
    args: [],
  } : isCodex ? {
    menuItemId: preset.id,
    mode: "codex",
    bypassPermissions: preset.bypassPermissions !== false,
    model: (preset.model ?? "").trim(),
    codexAccountId: preset.codexAccountId,
    initCommand: "",
    shell: "",
    args: [],
  } : {
    menuItemId: preset.id,
    mode: "command",
    bypassPermissions: true,
    unlockRegion: preset.unlockRegion === true ? true : undefined,
    initCommand: preset.command,
    shell: preset.shell.trim(),
    args: preset.args,
  };
  let t: Thread;
  try {
    t = await api.createTerminalThread(cwd, preset?.name.trim() || null, terminalConfig, botLink);
  } catch (err) {
    if (!botLink && supportsDelegate && delegateDraft) restoreNewSessionDelegateDraftIfEmpty(delegateDraft);
    throw err;
  }
  rememberThreadSnapshot(t);
  if (supportsDelegate && delegateDraft?.enabled && delegateDraft.targets.length > 0) {
    try {
      await applyDelegateDraftToThread(t.id, delegateDraft);
    } catch (err) {
      if (botLink) throw err;
      showToast(`应用指挥会话配置失败：${err instanceof Error ? err.message : String(err)}`);
    }
  }
  if (draft) {
    if (draft.displayText && typeof rememberPromptDisplay === "function") {
      rememberPromptDisplay(draft.text, draft.displayText);
    }
    saveSessionDraft(terminalDraftKey(t.id), draft.text, draft.images, isCli, draft.displayText);
  }
  const meta: ThreadMeta = {
    ...threadMetaFromThread(t, false),
    terminalThread: true,
  };
  const sameTarget = (typeof hostWindowTarget === "function" ? hostWindowTarget() : "") === initialTarget;
  if (sameTarget) {
    if (typeof noteNewRemoteTerminal === "function") noteNewRemoteTerminal(t.id);
    if (typeof prestartTerminalThread === "function") prestartTerminalThread(meta, { allowRemote: true });
  }
  const stayFocused = !background && state.currentId === initialCurrentId;
  if (stayFocused) {
    ++openThreadRequest;
    flush(() => {
      setState(s => {
        if (!s.threads.some(item => item.id === t.id)) {
          s.threads.unshift(meta);
        }
        Object.assign(s, {
          expanded: {},
          view: "home",
          currentId: t.id,
          items: [],
          plan: null,
          proposedPlan: null,
          cwd: t.cwd,
          title: t.title,
          agentKind: t.agentKind,
          model: "",
          mode: "",
          reasoningEffort: "",
          teamSkills: [],
          roamingPeer: null,
          loadingThread: false,
          threadLoadError: null,
          liveUsage: null,
        });
        s.running[t.id] = false;
      });
      createdThreadPaneBridge?.onThreadCreated(meta, resolvedTargetColumnId, {
        activateColumnFocus: true,
      });
    });
  } else {
    flush(() => {
      setState(s => {
        if (!s.threads.some(item => item.id === t.id)) {
          s.threads.unshift(meta);
        }
        s.running[t.id] = false;
      });
      if (!background) createdThreadPaneBridge?.onThreadCreated(meta, resolvedTargetColumnId, {
        activateColumnFocus: false,
      });
    });
  }
  reportActivity(true);
  void refreshThreads();
  void refreshProjects();
  return t.id;
}

/** 待创建会话的占位 id 前缀：永不落库，仅用于乐观进入聊天页。 */
export const PENDING_THREAD_PREFIX = "__pending__";
/** 乐观会话交接：真实 id → 占位 id。交接只是换名，界面不能当作切会话清屏重排。 */
export const optimisticHandoffs = new Map<string, string>();

export function isPendingThreadId(id: string | null | undefined): boolean {
  return !!id && id.startsWith(PENDING_THREAD_PREFIX);
}

/** 立即为终端/CLI 会话建表并拉起底层 PTY，避免在视图懒加载或 CLI 初始化完成前切换标签导致永久不初始化。 */
export function prestartTerminalThread(
  meta: ThreadMeta | null | undefined,
  options?: { allowRemote?: boolean },
): void {
  if (!meta?.terminalThread) return;
  const isRemote = isStarlinkActive() || isWebStarlinkMode() || Boolean(hostWindowTarget());
  if (isRemote && !options?.allowRemote) return;
  const cli = threadCliKind(meta);
  const mode = meta.terminalConfig?.mode;
  const isManagedCli = mode === "antigravity" || mode === "devin" || mode === "codex";
  const initCommand = isManagedCli
    ? ""
    : meta.terminalConfig != null
      ? (meta.terminalConfig.initCommand ?? "")
      : (state.settings?.terminalInitCommand ?? "");
  const cwd = meta.worktree?.path || meta.cwd || "";
  ensureThreadTerminalStarted(meta.id, cwd, {
    expectedCli: cli,
    initCommand,
    fontSize: state.settings?.terminalFontSize ?? 13,
    altScreen: cli === "antigravity" || cli === "codex",
    allowResume: true,
  });
}

export async function handoffAgyTerminalThread(
  sourceThreadId: string,
  targetAccountId: string,
  extraNote?: string,
): Promise<string> {
  const resolvedTargetColumnId = createdThreadPaneBridge?.captureTargetColumn(null, sourceThreadId) ?? null;
  const initialCurrentId = state.currentId;
  const initialTarget = hostWindowTarget();
  const result = await api.handoffAgyTerminalThread(
    sourceThreadId,
    targetAccountId,
    extraNote?.trim() || null,
  );
  const t = result.thread;
  const isAgyMode = t.terminalConfig?.mode === "antigravity";
  if (result.prompt) {
    saveSessionDraft(terminalDraftKey(t.id), result.prompt, [], isAgyMode);
  }
  rememberThreadSnapshot(t);
  const meta: ThreadMeta = {
    ...threadMetaFromThread(t, false),
    terminalThread: true,
  };
  if (hostWindowTarget() === initialTarget) {
    noteNewRemoteTerminal(t.id);
    prestartTerminalThread(meta, { allowRemote: true });
  }
  const stayFocused = state.currentId === initialCurrentId;
  if (stayFocused) {
    ++openThreadRequest;
    flush(() => {
      setState(s => {
        if (!s.threads.some(item => item.id === t.id)) {
          s.threads.unshift(meta);
        }
        Object.assign(s, {
          expanded: {},
          view: "home",
          currentId: t.id,
          items: [],
          plan: null,
          proposedPlan: null,
          cwd: t.cwd,
          title: t.title,
          agentKind: t.agentKind,
          model: "",
          mode: "",
          reasoningEffort: "",
          teamSkills: [],
          roamingPeer: null,
          loadingThread: false,
          threadLoadError: null,
          liveUsage: null,
        });
        s.running[t.id] = false;
      });
      createdThreadPaneBridge?.onThreadCreated(meta, resolvedTargetColumnId, {
        activateColumnFocus: true,
      });
    });
  } else {
    flush(() => {
      setState(s => {
        if (!s.threads.some(item => item.id === t.id)) {
          s.threads.unshift(meta);
        }
        s.running[t.id] = false;
      });
      createdThreadPaneBridge?.onThreadCreated(meta, resolvedTargetColumnId, {
        activateColumnFocus: false,
      });
    });
  }
  const targetAcc = state.antigravityAccounts?.accounts.find((acc) => acc.id === targetAccountId);
  const accName = targetAcc?.label?.trim() || targetAcc?.email?.trim() || "新账号";
  const detail = result.turnCount > 0
    ? `已带入 ${result.turnCount} 轮对话${result.artifactCount > 0 ? `与 ${result.artifactCount} 份文档` : ""}`
    : "已生成当前工作区交接文档";
  showToast(`已新建 ${accName} 接力会话（${detail}）`);
  reportActivity(true);
  void refreshThreads();
  void refreshProjects();
  return t.id;
}

export async function handoffCodexTerminalThread(
  sourceThreadId: string,
  targetAccountId: string,
  extraNote?: string,
): Promise<string> {
  const resolvedTargetColumnId = createdThreadPaneBridge?.captureTargetColumn(null, sourceThreadId) ?? null;
  const initialCurrentId = state.currentId;
  const initialTarget = hostWindowTarget();
  const result = await api.handoffCodexTerminalThread(
    sourceThreadId,
    targetAccountId,
    extraNote?.trim() || null,
  );
  const t = result.thread;
  const isCodexMode = t.terminalConfig?.mode === "codex";
  if (result.prompt) {
    saveSessionDraft(terminalDraftKey(t.id), result.prompt, [], isCodexMode);
  }
  rememberThreadSnapshot(t);
  const meta: ThreadMeta = {
    ...threadMetaFromThread(t, false),
    terminalThread: true,
  };
  if (hostWindowTarget() === initialTarget) {
    noteNewRemoteTerminal(t.id);
    prestartTerminalThread(meta, { allowRemote: true });
  }
  const stayFocused = state.currentId === initialCurrentId;
  if (stayFocused) {
    ++openThreadRequest;
    flush(() => {
      setState(s => {
        if (!s.threads.some(item => item.id === t.id)) {
          s.threads.unshift(meta);
        }
        Object.assign(s, {
          expanded: {},
          view: "home",
          currentId: t.id,
          items: [],
          plan: null,
          proposedPlan: null,
          cwd: t.cwd,
          title: t.title,
          agentKind: t.agentKind,
          model: "",
          mode: "",
          reasoningEffort: "",
          teamSkills: [],
          roamingPeer: null,
          loadingThread: false,
          threadLoadError: null,
          liveUsage: null,
        });
        s.running[t.id] = false;
      });
      createdThreadPaneBridge?.onThreadCreated(meta, resolvedTargetColumnId, {
        activateColumnFocus: true,
      });
    });
  } else {
    flush(() => {
      setState(s => {
        if (!s.threads.some(item => item.id === t.id)) {
          s.threads.unshift(meta);
        }
        s.running[t.id] = false;
      });
      createdThreadPaneBridge?.onThreadCreated(meta, resolvedTargetColumnId, {
        activateColumnFocus: false,
      });
    });
  }
  const targetAcc = state.codexAccounts?.accounts.find((acc) => acc.id === targetAccountId);
  const accName = targetAcc?.label?.trim() || targetAcc?.email?.trim() || "新账号";
  const detail = result.turnCount > 0
    ? `已带入 ${result.turnCount} 轮对话`
    : "已生成当前工作区交接文档";
  showToast(`已新建 ${accName} 接力会话（${detail}）`);
  reportActivity(true);
  void refreshThreads();
  void refreshProjects();
  return t.id;
}

/**
 * 任务链运行态：active 包含运行中或有待发提示词的整条父子链；
 * rootCount 只统计运行中的任务链，不把队列等待计入。
 */
export function runningTaskChains(): { active: Set<string>; rootCount: number } {
  return taskChains({
    threads: state.threads,
    isRunning: (id) => !!state.running[id],
    queuedThreads: Object.keys(state.promptQueued),
  });
}

/** 会话及其子孙（接力链）上的未读总数，与侧栏徽标口径一致。 */
export function chainUnreadTurns(thread: ThreadMeta | undefined): number {
  if (!thread) return 0;
  const ids = new Set<string>([thread.id]);
  let changed = true;
  while (changed) {
    changed = false;
    for (const candidate of state.threads) {
      if (candidate.parentThreadId && ids.has(candidate.parentThreadId) && !ids.has(candidate.id)) {
        ids.add(candidate.id);
        changed = true;
      }
    }
  }
  return state.threads.reduce(
    (sum, candidate) => sum + (ids.has(candidate.id) ? (state.unreadTurns[candidate.id] ?? 0) : 0),
    0,
  );
}

/**
 * 「打开未读消息」快捷键（含全局触发）：循环打开普通模式下有未读轮次的会话链。
 * 未读沿用侧栏列表口径；无未读时循环进行中的普通会话。
 */
export async function openNextUnreadThread(): Promise<void> {
  // 口径与侧栏列表一致：排除训练会话。
  const visible = state.threads.filter(
    (t) => !t.subagent && !t.experienceThread && !t.employeeThread,
  );
  const visibleIds = new Set(visible.map((t) => t.id));
  const unreadRoots = visible.filter(
    (t) => (!t.parentThreadId || !visibleIds.has(t.parentThreadId)) && chainUnreadTurns(t) > 0,
  );
  if (unreadRoots.length === 0) {
    const target = nextRunningThread(
      state.threads.filter(thread => !isPendingThreadId(thread.id)), state.currentId, state.running,
    );
    if (target) { setView("home"); await openThread(target.id); }
    return;
  }
  // 当前打开的会话在某条未读链上时取下一组，循环轮转；否则从第一组开始
  const currentIndex = unreadRoots.findIndex((root) => {
    let node = state.threads.find((t) => t.id === state.currentId);
    const seen = new Set<string>();
    while (node && !seen.has(node.id)) {
      if (node.id === root.id) return true;
      seen.add(node.id);
      node = state.threads.find((t) => t.id === node?.parentThreadId);
    }
    return false;
  });
  const root = unreadRoots[(currentIndex + 1) % unreadRoots.length];
  const target =
    latestFireStage(
      state.threads,
      root,
      (id) => !!state.running[id],
      (id) => state.unreadTurns[id] ?? 0,
      "unread",
    ) ?? root;
  setView("home");
  await openThread(target.id);
}

/**
 * 乐观创建本地会话：先切进聊天页并上屏用户消息，后台 create_thread 完成后
 * 把占位替换成真会话并补发首条提示词。失败时回退到首页并保留输入。
 * 与 worktree 的「会话先落库返回」同一体验目标：消除提交后到进入界面的卡顿。
 */
export function createThreadOptimistic(
  cwd: string,
  agentKind: AgentKind,
  model: string,
  mode: string,
  reasoningEffort: string,
  text: string,
  images: PromptImage[],
  ephemeral: boolean,
  _legacyScene = "", // Retain positional compatibility with delegate drafts.
  delegateDraft?: SessionDelegateDraft | null,
  targetColumnId?: string | null,
): void {
  if (!isSupportedAgentKind(agentKind)) throw new Error(`不支持的后端：${agentKind || "未指定"}，迁移未完成`);
  const submittedChapter = state.fateChapter;
  const pendingId = PENDING_THREAD_PREFIX + newBrowserUuid();
  const resolvedTargetColumnId = createdThreadPaneBridge?.captureTargetColumn(targetColumnId) ?? null;
  const hasDelegateDraft = Boolean(delegateDraft?.enabled && delegateDraft.targets.length > 0);
  if (hasDelegateDraft) {
    setPendingThreadDelegateDraft(pendingId, delegateDraft);
  }
  ++openThreadRequest;
  flush(() => {
    setState(s => { Object.assign(s, {
      expanded: {},
      view: "home",
      currentId: pendingId,
      items: [
        {
          type: "user",
          id: -Date.now(),
          text,
          images,
          ts: Date.now(),
        } as Item,
      ],
      plan: null,
      proposedPlan: null,
      cwd,
      title: "",
      agentKind,
      model,
      mode,
      reasoningEffort,
      teamSkills: [],
      loadingThread: false,
      threadLoadError: null,
    }); });
    createdThreadPaneBridge?.onPendingThreadStarted(pendingId, resolvedTargetColumnId);
  });
  bumpChatScrollToBottom();
  void (async () => {
    let createdId: string | null = null;
    try {
      const t = await api.createThread(
        cwd,
        agentKind,
        model || null,
        mode || null,
        reasoningEffort || null,
        ephemeral,
        false,
        null,
        null,
        null,
      );
      createdId = t.id;
      if (submittedChapter != null) rememberChapter(t.id, submittedChapter);
      void applyPendingPreset(t.id);
      if (hasDelegateDraft) {
        try {
          await applyDelegateDraftToThread(t.id, delegateDraft);
        } catch (err) {
          showToast(`应用指挥会话配置失败：${err instanceof Error ? err.message : String(err)}`);
        }
      }
      const storedAgentKind = t.agentKind;
      lastUsed.setMode(storedAgentKind, t.mode ?? "");
      lastUsed.setReasoningEffort(storedAgentKind, t.reasoningEffort ?? "");
      const meta = threadMetaFromThread(t, true);
      // 用户可能已切走（如在分屏另一列继续操作）：仍把新建会话自动挂到发起分屏列并后台续发，不抢占当前焦点列；
      // 切走后仅写入实时分屏视图，不把尚未发消息的空快照塞进 LRU 缓存。
      if (state.currentId === pendingId) {
        rememberThreadSnapshot(t);
        ++openThreadRequest;
        optimisticHandoffs.set(t.id, pendingId);
        flush(() => {
          setState(s => {
            if (Array.isArray(s.threads) && !s.threads.some(item => item.id === t.id)) {
              s.threads.unshift(meta);
            }
            Object.assign(s, {
              currentId: t.id,
              items: t.items,
              plan: (t.plan as PlanEntry[] | null) ?? null,
              proposedPlan: null,
              cwd: t.cwd,
              title: t.title,
              agentKind: storedAgentKind,
              model: t.model ?? "",
              mode: t.mode ?? "",
              reasoningEffort: t.reasoningEffort ?? "",
              teamSkills: t.teamSkills ?? [],
              loadingThread: false,
              threadLoadError: null,
            });
            s.running[t.id] = true;
          });
          if (paneThreads[pendingId]) setPaneThreads(s => { delete s[pendingId]; });
          if (paneExpanded[pendingId]) setPaneExpanded(s => { delete s[pendingId]; });
          createdThreadPaneBridge?.onThreadCreated(meta, resolvedTargetColumnId, {
            pendingId,
            activateColumnFocus: true,
          });
        });
        if (hasDelegateDraft) clearPendingThreadDelegateDraft(pendingId);
        reportActivity(true);
        await sendPromptTo(t.id, text, images);
      } else {
        if (hasDelegateDraft) clearPendingThreadDelegateDraft(pendingId);
        const pendingView = paneThreads[pendingId];
        const carriedItems = pendingView?.items.length
          ? snapshot(pendingView.items)
          : [{
              type: "user",
              id: -Date.now(),
              text,
              images,
              ts: Date.now(),
            } as Item];
        flush(() => {
          setState(s => {
            if (Array.isArray(s.threads) && !s.threads.some(item => item.id === t.id)) {
              s.threads.unshift(meta);
            }
            s.running[t.id] = true;
          });
          setPaneThreads(s => {
            delete s[pendingId];
            s[t.id] = {
              ...buildPaneViewFromThread(t, false),
              items: carriedItems,
            };
          });
          setPaneExpanded(s => { delete s[pendingId]; });
          createdThreadPaneBridge?.onThreadCreated(meta, resolvedTargetColumnId, {
            pendingId,
            activateColumnFocus: false,
          });
        });
        reportActivity(true);
        // 已切走：后台建好后直接发；走 sendPromptTo 统一拦截 /fire 等
        // 内置命令，running 状态由 deliverPrompt 维护。
        await sendPromptTo(t.id, text, images);
      }
      void refreshThreads();
      void refreshProjects();
      void ensureModelOptions(storedAgentKind);
    } catch (error) {
      if (hasDelegateDraft) clearPendingThreadDelegateDraft(pendingId);
      if (paneThreads[pendingId]) setPaneThreads(s => { delete s[pendingId]; });
      if (paneExpanded[pendingId]) setPaneExpanded(s => { delete s[pendingId]; });
      if (createdId) {
        const id = createdId;
        setState(s => { s.running[id] = false; });
        optimisticRunningThreads.delete(createdId);
      } else {
        createdThreadPaneBridge?.onPendingThreadFailed(pendingId);
      }
      if (state.currentId === pendingId || (createdId && state.currentId === createdId)) {
        rememberPromptDraft(text, images);
        if (hasDelegateDraft) restoreNewSessionDelegateDraftIfEmpty(delegateDraft);
        setState(s => { s.items = []; });
        setState(s => { s.currentId = null; s.teamSkills = []; });
        setView("home");
      } else if (!createdId && hasDelegateDraft) {
        restoreNewSessionDelegateDraftIfEmpty(delegateDraft);
      }
      showToast(`${createdId ? "消息发送失败" : "会话创建失败"}：${String(error)}`);
      console.error("optimistic create_thread failed", error);
    }
  })();
}

/** 记住最近一次选择的模型/模式，作为新会话默认值 */
export const lastUsed = {
  agentKind: (): AgentKind => {
    const kind = localStorage.getItem("fd:lastAgentKind");
    // alkaid 是 Lyra 旧名；孤立的 lastUsedModel 来源未知，不能默认挂到 Lyra。
    return kind === "alkaid" ? "lyra" : kind ?? (localStorage.getItem("fd:lastUsedModel") !== null ? "" : "lyra");
  },
  setAgentKind: (v: AgentKind) => localStorage.setItem("fd:lastAgentKind", v),
  model: (agentKind: AgentKind = "lyra") => {
    if (agentKind !== lastUsed.agentKind()) return "";
    return localStorage.getItem("fd:lastUsedModel") ?? localStorage.getItem(`fd:${agentKind}:lastModel`) ?? "";
  },
  /** 与 lastModel 成对保存的友好名；选项未到时触发器先显示它，避免闪裸 id */
  modelName: (agentKind: AgentKind = "lyra") => {
    if (agentKind !== lastUsed.agentKind()) return "";
    return localStorage.getItem("fd:lastUsedModelName") ?? localStorage.getItem(`fd:${agentKind}:lastModelName`) ?? "";
  },
  mode: (agentKind: AgentKind = "lyra") => localStorage.getItem(`fd:${agentKind}:lastMode`) ?? "",
  reasoningEffort: (agentKind: AgentKind = "lyra") =>
    localStorage.getItem(`fd:${agentKind}:lastReasoningEffort`) ?? "",
  setModel: (agentKind: AgentKind, v: string, name?: string | null) => {
    const prevModel = lastUsed.model(agentKind);
    const prevName = lastUsed.modelName(agentKind);
    lastUsed.setAgentKind(agentKind);
    localStorage.setItem("fd:lastUsedModel", v);
    const resolved =
      name?.trim() ||
      modelChoices(agentKind).find((c) => c.value === v)?.name ||
      (v && v === prevModel ? prevName : "");
    if (resolved) {
      localStorage.setItem("fd:lastUsedModelName", resolved);
    }
  },
  setModelName: (agentKind: AgentKind, name: string) => {
    const resolved = name.trim();
    if (!resolved) return;
    if (agentKind === lastUsed.agentKind()) localStorage.setItem("fd:lastUsedModelName", resolved);
  },
  setMode: (agentKind: AgentKind, v: string) => {
    localStorage.setItem(`fd:${agentKind}:lastMode`, v);
  },
  setReasoningEffort: (agentKind: AgentKind, v: string) =>
    localStorage.setItem(`fd:${agentKind}:lastReasoningEffort`, v),
};

function syncLyraConfigDefaultModel(agentKind: AgentKind, options: ModelOptions | null) {
  if (agentKind !== "lyra" || !options || options.pending) return;
  syncSimpleModeServerScenes(options);
  const configured = options.configOptions
    ?.find((option) => option.id === "model")
    ?.currentValue?.trim();
  if (!configured) return;

  const previous = lyraConfigDefaultModel();
  if (previous && previous !== configured && lastUsed.agentKind() === "lyra") {
    const remembered = lastUsed.model("lyra");
    if (!remembered || remembered === previous) {
      const choice = modelChoices("lyra").find((item) => item.value === configured);
      lastUsed.setModel("lyra", configured, choice?.name);
    }
  }
  setLyraConfigDefaultModel(configured);
}

function syncSimpleModeServerScenes(options: ModelOptions | null | undefined) {
  if (!options || options.pending || !options.serverSceneModels || !state.settings) return;
  const updated = mergeSimpleModeServerScenes(snapshot(state.settings), options.serverSceneModels);
  if (!updated) return;
  setState(s => { s.settings = updated; });
  const nextModel = updated.sceneModels.lightweight[0]?.model;
  if (nextModel) {
    const choice = modelChoices("lyra").find((item) => item.value === nextModel);
    lastUsed.setAgentKind("lyra");
    lastUsed.setModel("lyra", nextModel, choice?.name);
  }
  void api.setSettings(updated).catch(() => {});
}

export function isSubagentThread(id: string | null = state.currentId): boolean {
  return !!id && !!state.threads.find((thread) => thread.id === id)?.subagent;
}

export async function setThreadModel(model: string) {
  const id = state.currentId;
  if (!id || isSubagentThread(id)) return;
  await assertThreadBackend(id);
  setState(s => { s.model = model; });
  try {
    await api.setThreadModel(id, model || null);
  } catch (error) {
    // 被拒时以后端为准回滚选择
    await openThread(id).catch(() => {});
    void message(String(error), { kind: "error" });
  }
}

/** 切换模型或跨后端切换（Lyra ↔ Antigravity）。自动迁移未完成的旧会话在此由用户显式选择模型改绑。 */
export async function pickThreadModel(agentKind: AgentKind, model: string) {
  if (state.settings?.simpleMode) return;
  if (!isSupportedAgentKind(agentKind)) throw new Error(`不支持的后端：${agentKind || "未指定"}，迁移未完成`);
  const id = state.currentId;
  if (id && !isSubagentThread(id) && state.agentKind === "antigravity") {
    throw new Error("旧 Antigravity ACP 会话仅供查阅，请新建会话并选择新 AGY provider");
  }
  if (id && !isSubagentThread(id) && !isSupportedAgentKind(state.agentKind)) {
    try {
      if (agentKind === "lyra") {
        if (!model) throw new Error("请选择一个具体的 Lyra 模型以完成迁移");
        await api.bindThreadToLyra(id, model);
      } else {
        await api.setThreadAgent(id, agentKind, model || null, state.mode || null, state.reasoningEffort || null);
      }
    } catch (error) {
      void message(String(error), { kind: "error" });
      throw error;
    }
    await openThread(id);
    return;
  }
  if (id && !isSubagentThread(id) && agentKind !== state.agentKind) {
    try {
      await api.setThreadAgent(id, agentKind, model || null, state.mode || null, state.reasoningEffort || null);
    } catch (error) {
      await openThread(id).catch(() => {});
      void message(String(error), { kind: "error" });
      return;
    }
    await openThread(id);
    return;
  }
  await setThreadModel(model);
}

/** 后端主导的后端/模型变更（场景模型失效自动切换、自动模式转交）不经过 pickThreadModel，
 *  按列表 meta 同步当前会话，否则输入栏仍停留在切换前的后端与模型。 */
function syncThreadAgentFromMeta(meta: ThreadMeta) {
  const agentKind = meta.agentKind;
  if (agentKind === state.agentKind && (meta.model ?? "") === state.model) return;
  const switched = agentKind !== state.agentKind;
  setState(s => { s.agentKind = agentKind; s.model = meta.model ?? ""; });
  if (switched) {
    void ensureModelOptions(agentKind);
    void refreshSlashCommands(agentKind);
  }
}

export async function setThreadMode(mode: string) {
  const id = state.currentId;
  if (!id || isSubagentThread(id)) return;
  await assertThreadBackend(id);
  setState(s => { s.mode = mode; });
  lastUsed.setMode(state.agentKind, mode);
  await api.setThreadMode(id, mode || null);
}

/** Plan 模式收尾：切换到 Build 并提交实施指令 */
export async function implementProposedPlan(targetThreadId?: string) {
  const id = targetThreadId ?? state.currentId;
  const plan = id === state.currentId ? state.proposedPlan : (id ? paneThreads[id]?.proposedPlan ?? null : null);
  if (!plan || !id || isSubagentThread(id)) return;
  if (id === state.currentId) setState(s => { s.proposedPlan = null; });
  else setPaneThreads(s => { if (s[id]) s[id].proposedPlan = null; });
  if (id === state.currentId) {
    await setThreadMode("build");
    await sendPrompt(`请按以下计划开始实施：\n\n${plan}`);
  } else {
    await api.setThreadMode(id, "build");
    await sendPromptTo(id, `请按以下计划开始实施：\n\n${plan}`, []);
  }
}

export function dismissProposedPlan(targetThreadId?: string) {
  const id = targetThreadId ?? state.currentId;
  if (!id || id === state.currentId) {
    setState(s => { s.proposedPlan = null; });
  } else {
    setPaneThreads(s => { if (s[id]) s[id].proposedPlan = null; });
  }
}

export async function deleteThread(id: string) {
  const removedIds = new Set<string>([id]);
  let changed = true;
  while (changed) {
    changed = false;
    for (const thread of state.threads) {
      if (thread.parentThreadId && removedIds.has(thread.parentThreadId) && !removedIds.has(thread.id)) {
        removedIds.add(thread.id);
        changed = true;
      }
    }
  }
  await api.deleteThread(id);
  for (const removedId of removedIds) {
    void closeTerminalGroup(`thread:${removedId}`).catch(() => {});
    threadSnapshots.delete(removedId);
    visiblePaneThreadIds.delete(removedId);
    paneLoadRequests.delete(removedId);
    if (paneThreads[removedId]) setPaneThreads(s => { delete s[removedId]; });
    if (paneExpanded[removedId]) setPaneExpanded(s => { delete s[removedId]; });
  }
  const activeId = state.currentId;
  if (activeId && removedIds.has(activeId)) closeThread();
  await refreshThreads();
  if (state.currentId && !state.threads.some((thread) => thread.id === state.currentId)) {
    closeThread();
  }
}

/** 批量删除会话（运行中的由后端跳过），返回实际删除数量 */
export async function deleteThreads(ids: string[]): Promise<number> {
  const deleted = await api.deleteThreads(ids);
  for (const id of ids) {
    void closeTerminalGroup(`thread:${id}`).catch(() => {});
    threadSnapshots.delete(id);
    visiblePaneThreadIds.delete(id);
    paneLoadRequests.delete(id);
    if (paneThreads[id]) setPaneThreads(s => { delete s[id]; });
    if (paneExpanded[id]) setPaneExpanded(s => { delete s[id]; });
  }
  if (state.currentId && ids.includes(state.currentId)) closeThread();
  await refreshThreads();
  return deleted;
}

/** 项目侧栏一键清理：后端会保留星标会话及其所在会话树。 */
export async function deleteProjectThreads(ids: string[]): Promise<number> {
  const activeId = state.currentId;
  const deleted = await api.deleteProjectThreads(ids);
  for (const id of ids) {
    void closeTerminalGroup(`thread:${id}`).catch(() => {});
    threadSnapshots.delete(id);
    visiblePaneThreadIds.delete(id);
    paneLoadRequests.delete(id);
    if (paneThreads[id]) setPaneThreads(s => { delete s[id]; });
    if (paneExpanded[id]) setPaneExpanded(s => { delete s[id]; });
  }
  await refreshThreads();
  if (activeId && !state.threads.some((thread) => thread.id === activeId)) closeThread();
  return deleted;
}

export async function sendPrompt(
  text: string,
  images: PromptImage[] = [],
) {
  let id = state.currentId;
  if (!id || isSubagentThread(id) || (!text.trim() && images.length === 0)) return;
  if (await tryBuiltinPrompt(id, text, images)) return;
  // 在历史分支预览中追加提示词时才发生时间跳跃：先恢复该分支，再把新提示词
  // 发送到恢复出的会话。仅浏览或点击当前时间线不会恢复会话。
  if (timeMachineEditTarget?.threadId === id) {
    const target = timeMachineEditTarget;
    timeMachineEditTarget = null;
    const restored = await api.restoreTimeMachineCheckpoint(id, target.checkpointId);
    await refreshThreads();
    await openThread(restored.threadId);
    id = restored.threadId;
  }
  await deliverPrompt(id, text, images);
}

type StageInput = { currentPrompt: string; stagePrompt: string; stageIndex: number };

export const STAGE_COMMAND_PATTERN = /(^|\s)\/stage(\d*)(?:[ \t]+|(?=\r?\n)|$)/i;

function parseStageInput(input: string): StageInput | null {
  const match = STAGE_COMMAND_PATTERN.exec(input);
  if (!match) return null;
  const commandStart = match.index + match[1].length;
  const stageNumber = match[2] ? Number(match[2]) : 1;
  if (!Number.isSafeInteger(stageNumber) || stageNumber < 1) {
    throw new Error("Stage 编号必须从 1 开始，例如 /stage2 复核当前方案");
  }
  const stagePrompt = input.slice(commandStart + match[0].length - match[1].length).trim();
  if (!stagePrompt) throw new Error("请在 /stage 后输入新会话提示词，例如 /stage 复核当前方案");
  return { currentPrompt: input.slice(0, commandStart).trim(), stagePrompt, stageIndex: stageNumber - 1 };
}

async function startStageThread(
  sourceThreadId: string,
  prompt: string,
): Promise<void> {
  const thread = await api.createStageThread(sourceThreadId);
  const ownTitle = prompt.split(/\r?\n/, 1)[0].trim().slice(0, 40) || "Stage";
  await api.renameThread(thread.id, ownTitle);
  thread.title = ownTitle;
  rememberThreadSnapshot(thread);
  await refreshThreads();
  await openThread(thread.id);
  setState(s => { s.running[thread.id] = true; });
  // Stage 使用自己的任务生成标题，不沿用来源会话名；失败时保留上面的提示词兜底标题。
  void api.generateThreadTitle(thread.id, prompt.slice(0, 1200)).catch(() => {});
  try {
    await api.sendPrompt(thread.id, prompt);
  } catch (error) {
    setState(s => { s.running[thread.id] = false; });
    throw error;
  }
}

export { parseStageInput, startStageThread };

async function assertThreadBackend(threadId: string) {
  const agentKind = threadId === state.currentId
    ? state.agentKind
    : state.threads.find((thread) => thread.id === threadId)?.agentKind ?? (await api.getThread(threadId)).agentKind;
  if (!isSupportedAgentKind(agentKind)) {
    if (agentKind === "antigravity") throw new Error("旧 Antigravity ACP 会话仅供查阅，请新建会话并选择新 AGY provider");
    throw new Error(`不支持的后端：${agentKind || "未指定"}，迁移未完成，不能发送；请在模型选择器中选择 Lyra 模型改绑后继续`);
  }
}

/** 处理 /stage、/stage2、/fire、/plan 等内置命令。返回 true 表示已消费。 */
async function tryBuiltinPrompt(
  threadId: string,
  text: string,
  images: PromptImage[],
): Promise<boolean> {
  await assertThreadBackend(threadId);
  const builtInInput = text.trim();
  if (/^\/(?:setup-image|generate-image|edit-image)(?:\s|$)/i.test(builtInInput)) {
    assertBuiltinPrompt(text, images);
    const setup = /^\/setup-image(?:\s|$)/i.test(builtInInput);
    const edit = /^\/edit-image(?:\s|$)/i.test(builtInInput);
    const goal = builtInInput.replace(/^\/(?:setup-image|generate-image|edit-image)\s*/i, "").trim();
    const context = await api.imageCommandContext(!setup, images);
    await deliverPrompt(threadId, setup ? buildSetupImagePrompt(goal, context.configPath) : buildGenerateImagePrompt(goal, context, edit ? "edit" : "generate"), images, builtInInput);
    return true;
  }
  const stage = parseStageInput(builtInInput);
  if (stage) {
    if (images.length > 0) throw new Error("/stage 暂不支持附件");
    // 命令前有实质内容时，先作为普通提示追加到当前会话；Stage 随后独立启动。
    if (stage.currentPrompt) await deliverPrompt(threadId, stage.currentPrompt, []);
    await startStageThread(threadId, stage.stagePrompt);
    return true;
  }
  if (/^\/plan(?:\s|$)/i.test(builtInInput)) {
    const goal = builtInInput.replace(/^\/plan(?:[ \t]+|(?=\r?\n)|$)/i, "").trim();
    if (!goal) throw new Error("请在 /plan 后输入规划目标，例如 /plan 设计登录流程");
    // 不切入 Plan 模式：仅静默展开为「先规划、少追问」提示词，仍走 Build。
    await deliverPrompt(threadId, buildPlanPrompt(goal), images, builtInInput);
    return true;
  }
  if (/^\/easy(?:\s|$)/i.test(builtInInput)) {
    const goal = builtInInput.replace(/^\/easy(?:[ \t]+|(?=\r?\n)|$)/i, "").trim();
    if (!goal) throw new Error("请在 /easy 后输入明确的小修改目标，例如 /easy 修复这个类型错误");
    await deliverPrompt(threadId, buildEasyPrompt(goal), images, builtInInput);
    return true;
  }
  if (/^\/fire(?:\s|$)/i.test(builtInInput)) {
    if (images.length > 0) throw new Error("/fire 暂不支持附件");
    const parsed = parseFireInput(builtInInput);
    await startFireRelay(parsed.goal, parsed.acceptanceCriteria, threadId, builtInInput);
    return true;
  }
  if (/^\/setup(?:\s|$)/i.test(builtInInput)) {
    const goal = builtInInput.replace(/^\/setup(?:[ \t]+|(?=\r?\n)|$)/i, "").trim();
    if (!goal) throw new Error("请在 /setup 后输入要接入的模型，例如 /setup qwen3.8");
    // /setup 由 agent 修改本地 config.jsonc；本轮结束后复用设置页的刷新机制，
    // 让 Lyra 立刻重读配置并刷新模型列表，而不要求用户手动点「刷新配置」。
    pendingSetupConfigRefresh.add(threadId);
    try {
      await deliverPrompt(threadId, buildIntegrateModelPrompt(goal), images, builtInInput);
    } catch (error) {
      pendingSetupConfigRefresh.delete(threadId);
      throw error;
    }
    return true;
  }
  if (/^\/target(?:\s|$)/i.test(builtInInput)) {
    throw new Error("/target 只能与 /fire 一起发送");
  }
  return false;
}

/** 创建会话 / 暂存前提前校验内置命令，避免 worktree 建完才发现 /fire 非法。 */
export function assertBuiltinPrompt(text: string, images: PromptImage[] = []) {
  const builtInInput = text.trim();
  if (/^\/(?:setup-image|generate-image|edit-image)(?:\s|$)/i.test(builtInInput)) {
    if (/^\/setup-image(?:\s|$)/i.test(builtInInput) && images.length > 0) throw new Error("/setup-image 不支持附件，请用 /generate-image 或 /edit-image 提交参考图");
    if (images.some((image) => !["image/png", "image/jpeg", "image/webp"].includes(image.mimeType))) throw new Error("参考图仅支持 PNG、JPEG 和 WebP");
    if (/^\/generate-image\s*$/i.test(builtInInput)) throw new Error("请在 /generate-image 后输入图片描述");
    if (/^\/edit-image\s*$/i.test(builtInInput)) throw new Error("请在 /edit-image 后输入修改要求，并附上或指定要编辑的原图");
    return;
  }
  const stage = parseStageInput(builtInInput);
  if (stage) {
    if (images.length > 0) throw new Error("/stage 暂不支持附件");
    return;
  }
  if (/^\/plan(?:\s|$)/i.test(builtInInput)) {
    const goal = builtInInput.replace(/^\/plan(?:[ \t]+|(?=\r?\n)|$)/i, "").trim();
    if (!goal) throw new Error("请在 /plan 后输入规划目标，例如 /plan 设计登录流程");
    return;
  }
  if (/^\/easy(?:\s|$)/i.test(builtInInput)) {
    const goal = builtInInput.replace(/^\/easy(?:[ \t]+|(?=\r?\n)|$)/i, "").trim();
    if (!goal) throw new Error("请在 /easy 后输入明确的小修改目标，例如 /easy 修复这个类型错误");
    return;
  }
  if (/^\/fire(?:\s|$)/i.test(builtInInput)) {
    if (images.length > 0) throw new Error("/fire 暂不支持附件");
    parseFireInput(builtInInput);
    return;
  }
  if (/^\/setup(?:\s|$)/i.test(builtInInput)) {
    const goal = builtInInput.replace(/^\/setup(?:[ \t]+|(?=\r?\n)|$)/i, "").trim();
    if (!goal) throw new Error("请在 /setup 后输入要接入的模型，例如 /setup qwen3.8");
    return;
  }
  if (/^\/target(?:\s|$)/i.test(builtInInput)) {
    throw new Error("/target 只能与 /fire 一起发送");
  }
}

/**
 * 向指定会话投递普通提示词（含 Fire 阶段续跑）。不处理内置命令。一律 Build。
 * typed 为用户原始输入：发送内容被系统改写时，会话中默认只显示它（仅影响显示）。
 */
async function deliverPrompt(
  threadId: string,
  text: string,
  images: PromptImage[],
  typed = text,
  hiddenContext?: string,
) {
  if (isSubagentThread(threadId)) return;
  await assertThreadBackend(threadId);
  rememberPromptDisplay(text, typed);
  // 后端 user 事件到达前先把用户刚发送的内容上屏，避免首轮仍显示“请在下方输入”。
  // applyUpsert / applyPaneOp 收到真实 user item 后会移除这个负 id 临时项。
  const isForeground = state.currentId === threadId;
  const bgPane = !isForeground ? paneThreads[threadId] : undefined;
  const needsBgOptimistic = !!(bgPane && !bgPane.items.some((item) => item.type === "user" && item.id < 0));
  const optimisticId = isForeground || needsBgOptimistic ? -Date.now() : null;
  if (optimisticId !== null) {
    const optimisticItem = {
      type: "user",
      id: optimisticId,
      text: typed,
      images,
      ts: Date.now(),
    } as Item;
    if (isForeground) {
      setState(s => { s.items.push(optimisticItem); });
    } else if (needsBgOptimistic) {
      setPaneThreads(s => { s[threadId]?.items.push(optimisticItem); });
    }
  }
  // 当前会话的乐观上屏已触发吸底；发给其它列时也让该列自己的侧栏能响应，但不得带动当前列。
  bumpChatScrollToBottom(threadId);

  // Fire 阶段在暂停后，或已经产出过判断后，仍允许用户从该会话补充提示继续流程。
  // 本轮正常结束时会重新进入自动验收，而不是退化成不受跟踪的普通会话。
  const resumedFireStep = resumeFireRelay(threadId);
  const currentMode = state.currentId === threadId ? state.mode : "";
  setState(s => { s.proposedPlan = null; });
  optimisticRunningThreads.add(threadId);
  setState(s => { s.running[threadId] = true; });
  try {
    // ThreadMeta 不持久化 mode：非当前会话按未知处理，无条件在后端置为 build。
    // 一律 Build：含历史 Plan 会话、以及后端原生 bypass/agent 等。
    if ((currentMode || "").toLowerCase() !== "build") {
      await api.setThreadMode(threadId, "build");
      if (state.currentId === threadId) {
        setState(s => { s.mode = "build"; });
        lastUsed.setMode(state.agentKind, "build");
      }
    }
    // 判断阶段被重新唤起时仍然只是验收者：补充内容要并入本轮核验，实现工作交给
    // 下一个执行阶段，否则判断会话会自己动手改项目。
    const outbound = resumedFireStep?.role === "judge"
      ? fireJudgeResumePrompt(text)
      : text;
    rememberPromptDisplay(outbound, typed);
    const displayText = typed !== outbound ? typed : undefined;
    await api.sendPrompt(threadId, outbound, images, displayText, hiddenContext);
  } catch (e) {
    optimisticRunningThreads.delete(threadId);
    if (optimisticId !== null) {
      if (state.currentId === threadId) {
        setState(s => { s.items = s.items.filter(item => item.id !== optimisticId); });
      } else if (paneThreads[threadId]) {
        setPaneThreads(s => {
          if (s[threadId]) s[threadId].items = s[threadId].items.filter(item => item.id !== optimisticId);
        });
      }
    }
    if (resumedFireStep && fireRelaySteps.get(threadId) === resumedFireStep) {
      fireRelaySteps.delete(threadId);
      suspendedFireRelaySteps.set(threadId, resumedFireStep);
      persistFireRelayState();
    }
    setState(s => { s.running[threadId] = false; });
    throw e;
  }
}

type FireRelayStep = {
  rootId: string;
  goal: string;
  acceptanceCriteria: string | null;
  role: "work" | "judge";
  attempt: number;
};

const fireRelaySteps = new Map<string, FireRelayStep>();
// 已发送 /setup、等待该轮结束后重载 Lyra 本地配置的会话。
const pendingSetupConfigRefresh = new Set<string>();
// 中断不丢弃 Fire 上下文。用户在阶段再次发言时可重新挂回自动验收流程，
// 同时避免网络错误把一次尚未完成的响应误当成最终结论送去判断。
const suspendedFireRelaySteps = new Map<string, FireRelayStep>();
// 正常结束的阶段也保留流程身份。否则它一旦创建判断会话便会从 fireRelaySteps
// 删除，用户回到该阶段补充内容时只能进行普通对话，后续结果不会再触发验收。
const fireRelayStepHistory = new Map<string, FireRelayStep>();
// 每条 Fire 链只允许最后一个会话继续推进。显式记录最后会话，避免旧阶段补充消息
// 分叉流程，也避免中断事件遗留的 active 记录挡住最后阶段恢复。
const latestFireThreadByRoot = new Map<string, string>();
const completedFireRoots = new Set<string>();
const FIRE_RELAY_STATE_KEY = "fd:fireRelayState:v1";
const FIRE_MAX_ATTEMPTS = 20;

type PersistedFireRelayState = {
  steps: [string, FireRelayStep][];
  latest: [string, string][];
  completed: string[];
};

function persistFireRelayState() {
  const steps = new Map(fireRelayStepHistory);
  for (const [threadId, step] of fireRelaySteps) steps.set(threadId, step);
  for (const [threadId, step] of suspendedFireRelaySteps) steps.set(threadId, step);
  const snapshot: PersistedFireRelayState = {
    steps: [...steps],
    latest: [...latestFireThreadByRoot],
    completed: [...completedFireRoots],
  };
  try {
    localStorage.setItem(FIRE_RELAY_STATE_KEY, JSON.stringify(snapshot));
  } catch {
    // 持久化失败不能打断当前 Fire 流程；本次窗口内仍由内存状态继续跟踪。
  }
}

function restoreFireRelayState() {
  try {
    const snapshot = JSON.parse(
      localStorage.getItem(FIRE_RELAY_STATE_KEY) ?? "null",
    ) as PersistedFireRelayState | null;
    if (!snapshot || !Array.isArray(snapshot.steps) || !Array.isArray(snapshot.latest)) return;
    for (const [threadId, step] of snapshot.steps) {
      if (
        !threadId || !step?.rootId || !step.goal ||
        (step.role !== "work" && step.role !== "judge") ||
        !Number.isInteger(step.attempt)
      ) continue;
      // 重启时不能假定上次正在执行的 turn 已正常结束，统一按暂停恢复，避免把
      // 半截回复直接送去验收；用户继续该会话后仍会回到完整 Fire 流程。
      suspendedFireRelaySteps.set(threadId, step);
      fireRelayStepHistory.set(threadId, step);
    }
    for (const [rootId, threadId] of snapshot.latest) {
      if (rootId && threadId) latestFireThreadByRoot.set(rootId, threadId);
    }
    if (Array.isArray(snapshot.completed)) {
      for (const rootId of snapshot.completed) if (rootId) completedFireRoots.add(rootId);
    }
  } catch {
    localStorage.removeItem(FIRE_RELAY_STATE_KEY);
  }
}

restoreFireRelayState();

type ParsedFireInput = {
  goal: string;
  acceptanceCriteria: string | null;
};

function parseFireInput(input: string): ParsedFireInput {
  const body = input.replace(/^\/fire(?:[ \t]+|(?=\r?\n)|$)/i, "");
  const targetMatches = [...body.matchAll(/^\/target(?:[ \t]+(.*)|[ \t]*)$/gim)];
  if (targetMatches.length > 1) throw new Error("每个 /fire 只能指定一次 /target");

  const target = targetMatches[0];
  if (!target || target.index === undefined) {
    return { goal: body.trim(), acceptanceCriteria: null };
  }

  const goal = body.slice(0, target.index).trim();
  const firstRule = target[1]?.trim() ?? "";
  const remainingRules = body.slice(target.index + target[0].length).trim();
  const acceptanceCriteria = [firstRule, remainingRules].filter(Boolean).join("\n");
  if (!acceptanceCriteria) throw new Error("请在 /target 后输入验收规则");
  return { goal, acceptanceCriteria };
}

function fireConclusion(thread: Thread): string {
  return [...thread.items]
    .reverse()
    .find((item): item is Extract<Item, { type: "assistant" }> =>
      item.type === "assistant" && !!item.text.trim())?.text.trim() ?? "（会话没有给出结论）";
}

function fireWorkPrompt(goal: string, previousVerdict?: string): string {
  const resultNote = `最终回复保持简短、只写可核实的信息：完成结果、实际改动的文件或产物、验证结果；只有确实存在时才写未完成项或阻塞。不要复述任务、输出泛泛总结或编造后续建议。`;

  if (!previousVerdict) {
    return `直接在当前项目中完成下面的目标，不要只给建议或方案。开始前先检查项目现状、已有实现和未提交改动，在已有基础上推进并避免覆盖现有成果。\n\n目标：\n${goal}\n\n${resultNote}`;
  }

  return `这是一个独立的后续执行阶段，你看不到之前阶段的完整对话。先检查当前项目状态、版本控制差异和相关文件，确认已有成果；不要从零重做，只处理上次验收明确指出的未满足项。验收内容是线索而不是项目事实，修改前请自行核实。\n\n目标：\n${goal}\n\n上次验收结果：\n${previousVerdict}\n\n${resultNote}`;
}

function fireJudgePrompt(step: FireRelayStep, conclusion: string): string {
  const criteria = step.acceptanceCriteria
    ? `以下验收规则具有最高优先级且每一条都必须满足：\n${step.acceptanceCriteria}\n\n逐条核验这些规则；任何一条不满足或无法从项目状态中确认，都必须判定为不符合。目标描述和执行阶段说明不能替代、弱化或改写验收规则。`
    : `根据目标逐项核验实际完成情况；任何关键要求不满足或无法确认，都必须判定为不符合。`;
  return `你是独立验收者，不要继续实现或修改任务。\n\n目标：\n${step.goal}\n\n${criteria}\n\n执行阶段的最终说明（仅作为定位线索，不是完成证据）：\n${conclusion}\n\n请检查当前项目的实际状态、版本控制差异、相关文件和可用的验证结果，不要依据执行阶段回复的篇幅、格式或自述做判断。必须主动选择成本最低且足以覆盖改动的验证方式，并检查目标产物在实际使用场景中的错误信号，例如编译或类型错误、测试失败、启动或运行异常、控制台报错、无效 API 调用以及关键交互不可用。只要存在与本次目标相关的未解释错误、验证失败，或因错误导致关键行为无法验证，就必须判定为不符合；不得因为部分功能存在、界面看似完成或执行阶段声称完成而放宽。若受环境限制无法执行必要验证，也应判定为无法确认而不符合，并说明限制。\n\n回复应简洁：先给出逐条验收结果；若不符合，只列出未满足项、依据和下一阶段需要采取的具体动作；若符合，只列出实际执行过的验证及关键证据。不要复述无关的阶段总结。最后必须单独输出一行 FIRE_ACCEPTED 或 FIRE_REJECTED，且该标记必须是回复的最后一行。`;
}

function fireJudgeResumePrompt(text: string): string {
  return `当前会话仍处于 Fire 自动验收流程的判断阶段：你只做核验，不要实现功能、修改文件或执行任何写操作，需要改动的部分会由下一个执行阶段完成。\n\n用户补充：\n${text}\n\n请结合该补充重新核验当前项目的实际状态；补充中若包含新的要求，同样纳入本次核验，未满足即判定为不符合，并写清未满足项和下一阶段需要采取的具体动作。最后必须单独输出一行 FIRE_ACCEPTED 或 FIRE_REJECTED，且该标记必须是回复的最后一行。`;
}

function fireStepTitle(step: FireRelayStep, status = ""): string {
  let base: string;
  if (step.role === "judge") {
    base = `[Fire] 判断 ${step.attempt}`;
  } else if (step.attempt === 1) {
    base = `[Fire] 目标 · ${step.goal.slice(0, 28)}`;
  } else {
    base = `[Fire] 阶段 ${step.attempt}`;
  }
  return status ? `${base} · ${status}` : base;
}

function resumeFireRelay(threadId: string): FireRelayStep | null {
  const step = fireRelaySteps.get(threadId)
    ?? suspendedFireRelaySteps.get(threadId)
    ?? fireRelayStepHistory.get(threadId);
  if (!step || latestFireThreadByRoot.get(step.rootId) !== threadId) return null;

  // 用户在最后会话继续对话时原样执行其提示，只撤销该链上一次的暂停或最终结果，
  // 让这次回复结束后重新按当前阶段角色推进；旧阶段仍不能分叉流程。
  const wasCompleted = completedFireRoots.delete(step.rootId);
  for (const [activeId, activeStep] of fireRelaySteps) {
    if (activeId !== threadId && activeStep.rootId === step.rootId) {
      fireRelaySteps.delete(activeId);
      suspendedFireRelaySteps.set(activeId, activeStep);
    }
  }
  const wasSuspended = suspendedFireRelaySteps.delete(threadId);
  fireRelaySteps.set(threadId, step);
  if (wasSuspended || wasCompleted) {
    // 标题恢复不应阻塞用户刚提交的提示。
    void api.renameThread(threadId, fireStepTitle(step)).then(refreshThreads).catch(() => {});
  }
  persistFireRelayState();
  return step;
}

async function createFireThread(
  step: FireRelayStep,
  title: string,
  prompt: string,
): Promise<string> {
  const root = await api.getThread(step.rootId);
  if (!isSupportedAgentKind(root.agentKind)) throw new Error(`不支持的后端：${root.agentKind || "未指定"}，迁移未完成`);
  const thread = await api.createThread(
    root.cwd,
    root.agentKind,
    root.model ?? null,
    "build",
    null,
    false,
    false,
    null,
    null,
    step.rootId,
  );
  await api.renameThread(thread.id, title);
  fireRelaySteps.set(thread.id, step);
  fireRelayStepHistory.set(thread.id, step);
  latestFireThreadByRoot.set(step.rootId, thread.id);
  persistFireRelayState();
  await refreshThreads();
  // 用户正在看这条 Fire 链时才切到新阶段；看别的会话时后台继续跑。
  if (isViewingFireChain(step.rootId)) await openThread(thread.id);
  setState(s => { s.running[thread.id] = true; });
  await api.sendPrompt(thread.id, prompt);
  return thread.id;
}

function isViewingFireChain(rootId: string): boolean {
  const currentId = state.currentId;
  if (!currentId) return false;
  if (currentId === rootId) return true;
  const step = fireRelayStepHistory.get(currentId)
    ?? fireRelaySteps.get(currentId)
    ?? suspendedFireRelaySteps.get(currentId);
  return step?.rootId === rootId;
}

async function advanceFireRelay(threadId: string) {
  const step = fireRelaySteps.get(threadId);
  if (!step) return;
  fireRelaySteps.delete(threadId);
  persistFireRelayState();
  const thread = await api.getThread(threadId);
  if (step.role === "work") {
    const conclusion = fireConclusion(thread);
    await createFireThread(
      { ...step, role: "judge" },
      `[Fire] 判断 ${step.attempt}`,
      fireJudgePrompt(step, conclusion),
    );
    return;
  }

  const verdict = fireConclusion(thread);
  if (/FIRE_ACCEPTED\s*$/i.test(verdict)) {
    completedFireRoots.add(step.rootId);
    persistFireRelayState();
    await api.renameThread(thread.id, `[Fire] 判断 ${step.attempt} · 符合`);
    await refreshThreads();
    await api.notifyFireDone(thread.id, true);
    return;
  }
  if (step.attempt >= FIRE_MAX_ATTEMPTS) {
    completedFireRoots.add(step.rootId);
    persistFireRelayState();
    await api.renameThread(thread.id, `[Fire] 判断 ${step.attempt} · 已停止`);
    await refreshThreads();
    await api.notifyFireDone(thread.id, false);
    return;
  }
  await createFireThread(
    {
      rootId: step.rootId,
      goal: step.goal,
      acceptanceCriteria: step.acceptanceCriteria,
      role: "work",
      attempt: step.attempt + 1,
    },
    `[Fire] 阶段 ${step.attempt + 1}`,
    fireWorkPrompt(step.goal, verdict),
  );
}

async function suspendFireRelay(threadId: string, manual: boolean) {
  const step = fireRelaySteps.get(threadId);
  if (!step) return;
  fireRelaySteps.delete(threadId);
  suspendedFireRelaySteps.set(threadId, step);
  persistFireRelayState();
  await api.renameThread(threadId, fireStepTitle(step, manual ? "已暂停" : "异常暂停"));
  await refreshThreads();
  // 手动停止和异常都只暂停当前阶段，不结束 Fire。用户继续发送后会恢复自动验收。
}

export async function startFireRelay(
  goal: string,
  acceptanceCriteria: string | null = null,
  threadId?: string | null,
  typed = goal,
) {
  const rootId = threadId ?? state.currentId;
  if (isSubagentThread(rootId)) return;
  const trimmed = goal.trim();
  if (!rootId || !trimmed) throw new Error("请在 /fire 后输入目标");
  // 首页刚创建会话后会立即发送首条提示，此时异步 refreshThreads 可能尚未完成；
  // 直接读取后端快照，不能依赖列表中已经出现该会话。
  const root = await api.getThread(rootId);
  if (!isSupportedAgentKind(root.agentKind)) throw new Error(`不支持的后端：${root.agentKind || "未指定"}，迁移未完成`);
  if (root.roamingRole) {
    throw new Error("/fire 仅支持本地普通会话");
  }
  if (state.running[rootId]) throw new Error("请等待当前会话结束后再启动 /fire");
  // Fire 始终执行而不是规划；根会话和后续所有阶段都强制使用 Build。
  await api.setThreadMode(rootId, "build");
  if (state.currentId === rootId) setState(s => { s.mode = "build"; });
  await api.renameThread(rootId, `[Fire] 目标 · ${trimmed.slice(0, 28)}`);
  suspendedFireRelaySteps.delete(rootId);
  completedFireRoots.delete(rootId);
  const rootStep: FireRelayStep = {
    rootId,
    goal: trimmed,
    acceptanceCriteria,
    role: "work",
    attempt: 1,
  };
  fireRelaySteps.set(rootId, rootStep);
  fireRelayStepHistory.set(rootId, rootStep);
  latestFireThreadByRoot.set(rootId, rootId);
  persistFireRelayState();
  await refreshThreads();
  // 远程或其它非 Composer 入口启动时，用户可能正在看别的会话；必须发到 rootId。
  if (state.currentId === rootId) bumpChatScrollToBottom(rootId);
  setState(s => { s.proposedPlan = null; });
  setState(s => { s.running[rootId] = true; });
  try {
    const prompt = fireWorkPrompt(trimmed);
    rememberPromptDisplay(prompt, typed);
    await api.sendPrompt(rootId, prompt, []);
  } catch (e) {
    if (fireRelaySteps.get(rootId) === rootStep) {
      fireRelaySteps.delete(rootId);
      suspendedFireRelaySteps.set(rootId, rootStep);
      persistFireRelayState();
    }
    setState(s => { s.running[rootId] = false; });
    throw e;
  }
}

async function handleFireStart(threadId: string, text: string) {
  const parsed = parseFireInput(text.trim());
  await startFireRelay(parsed.goal, parsed.acceptanceCriteria, threadId, text);
}

/** ChatView 订阅：发送新提示词时强制滚到底 */
const [chatScrollToBottomTick, setChatScrollToBottomTick] = createSignal(0);
/** 最近一次发送滚动针对的会话；世界线侧栏只在自己的会话发送时恢复吸底。 */
let chatScrollToBottomThreadId: string | null = null;

/** 全局轻提示（非 alert）：showToast 展示数秒后自动消失，不阻断操作；可选附带点击跳转动作。 */
export interface ToastAction {
  label?: string;
  onClick: () => void;
}
export interface ToastPayload {
  id: number;
  text: string;
  action?: ToastAction;
}
const [toastPayload, setToastPayload] = createSignal<ToastPayload | null>(null);
let toastTimer: ReturnType<typeof setTimeout> | undefined;
let toastSeq = 0;
export function toastPayloadSignal() {
  return toastPayload();
}
export function toastMessageSignal() {
  return toastPayload()?.text ?? null;
}
export function dismissToast() {
  clearTimeout(toastTimer);
  setToastPayload(null);
}
export function showToast(text: string, ms = 3600, action?: ToastAction) {
  setToastPayload({ id: ++toastSeq, text, action });
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => setToastPayload(null), ms);
}

const [timeMachineChangedTick, setTimeMachineChangedTick] = createSignal(0);
let timeMachineEditTarget: { threadId: string; checkpointId: string } | null = null;
export function setTimeMachineEditTarget(
  target: { threadId: string; checkpointId: string } | null,
) {
  timeMachineEditTarget = target;
}
export function chatScrollToBottomSignal() {
  return chatScrollToBottomTick();
}
export function chatScrollToBottomThread() {
  return chatScrollToBottomThreadId;
}
export function timeMachineChangedSignal() {
  return timeMachineChangedTick();
}
function bumpChatScrollToBottom(threadId: string | null = state.currentId) {
  chatScrollToBottomThreadId = threadId;
  setChatScrollToBottomTick((n) => n + 1);
}

/** 本地 worktree 会话：worktree 在后台创建，暂存首条提示词，就绪后（acp:worktree-ready）再自动发送 */
const pendingWorktreePrompts = new Map<
  string,
  {
    text: string;
    images: PromptImage[];
  }
>();

function flushWorktreePrompt(threadId: string) {
  const prompt = pendingWorktreePrompts.get(threadId);
  if (!prompt) return;
  pendingWorktreePrompts.delete(threadId);
  void sendPromptTo(threadId, prompt.text, prompt.images).catch((error) => {
    console.error("worktree prompt flush failed", error);
  });
}

function stashWorktreePrompt(
  threadId: string,
  text: string,
  images: PromptImage[],
) {
  if (!text.trim() && images.length === 0) return;
  pendingWorktreePrompts.set(threadId, { text, images });
  // create_thread 可能直接复用已就绪的 worktree，或后台 ready 事件可能先于 invoke 返回。
  // 主动核对持久化状态，避免首条提示词永远留在暂存 Map。
  void api
    .getThread(threadId)
    .then((thread) => {
      if (thread.worktree && thread.cwd === thread.worktree.path) flushWorktreePrompt(threadId);
    })
    .catch((error) => console.error("getThread after worktree creation failed", error));
}

/**
 * 向指定会话发送（不依赖 currentId）。
 * 所有「已知 threadId 的提示词投递」应走这里，以便统一拦截 /fire 等内置命令
 * （worktree 就绪补发、以及未来其它非 Composer 入口）。
 */
export async function sendPromptTo(
  threadId: string,
  text: string,
  images: PromptImage[],
  options?: { displayText?: string; hiddenContext?: string },
) {
  if (isSubagentThread(threadId) || (!text.trim() && images.length === 0)) return;
  if (await tryBuiltinPrompt(threadId, text, images)) return;
  await deliverPrompt(threadId, text, images, options?.displayText?.trim() || text, options?.hiddenContext);
}

export interface ChromeExtLiveStatus {
  connected: boolean;
  browser?: string | null;
  browsers?: string[];
  incognitoAllowed?: boolean | null;
  installedVersion?: string | null;
  bundledVersion?: string | null;
  outdated?: boolean;
  extensionDir?: string;
  extensionId?: string;
}

/** 实时 Chrome 扩展连接状态（由后端 `browser:ext-status` 事件主动推送）。 */
export const [chromeExtStatus, setChromeExtStatus] = createSignal<ChromeExtLiveStatus | null>(null);

/** 0-LLM 确定性冷启动：复制扩展路径并在资源管理器打开扩展目录，避免每次装扩展都跑 60s LLM RPA。 */
export async function openChromeExtensionQuickGuide(status: {
  extensionDir: string;
  bundledVersion?: string | null;
}): Promise<void> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(status.extensionDir);
    }
  } catch {
    // 忽略无焦点剪贴板权限错误，仍然打开目录
  }
  try {
    await api.openInExplorer(status.extensionDir);
  } catch {
    // 忽略打开目录失败
  }
  showToast(
    `已复制扩展目录并打开文件夹：在 Chrome 打开 chrome://extensions → 开启右上角「开发者模式」→ 点「加载已解压的扩展程序」粘贴路径即可（版本 ${status.bundledVersion ?? "最新"}）`,
    9000,
  );
}

/** 在临时目录检查并安装扩展：默认优先确定性检查/快速引导，需全自动操作时可由剑来接管。 */
export async function installChromeExtensionWithJianlai(
  status: {
    chromePath: string | null;
    extensionDir: string;
    extensionId: string;
    bundledVersion?: string | null;
    connected?: boolean;
    incognitoAllowed?: boolean | null;
    outdated?: boolean;
  },
  options?: { useJianlaiAssist?: boolean },
) {
  if (status.connected && status.incognitoAllowed && status.outdated === false) {
    showToast("Nova Chrome 扩展已是最新版本并已开启无痕模式 ✓", 4000);
    return;
  }
  if (options?.useJianlaiAssist === false) {
    await openChromeExtensionQuickGuide(status);
    return;
  }
  // 顺手复制目录作为零摩擦兜底，再启动精简剑来辅助会话。
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(status.extensionDir);
    }
  } catch {
    // ignore
  }
  const version = status.bundledVersion ?? "Nova 自带版本";
  const { agentKind, model } = state.settings?.simpleMode ? await fetchSimpleModeTarget(api) : sceneModel("computer");
  const id = await createThread(await api.scratchDir(), agentKind, model, "build", "");
  await sendPromptTo(id, [
    `请为 Google Chrome 安装 Nova 自带的 Chrome 扩展（目标版本 ${version}）。速度优先：已确定的动作尽量合并在一次 run_steps 的 steps 数组中，不为经验搜索、保存或反馈增加任何检查。`,
    `0. 先调用 browser_debug(kind="status") 检测真实 Chrome 扩展连接状态（即使开启了无头模式也会直接返回扩展状态；禁止调用旧的工具名或通过 shell 探测本地端口/配置）：若 connected === true、incognitoAllowed === true、outdated === false，且 version 等于 "${version}"（若返回 extensions 列表，其中每项的 version 也都等于 "${version}"），则说明已是最新且无痕已开，立即用一句话汇报并结束，不要调用桌面工具。否则记下不符合的项（未连接 / 过期 / 未允许无痕 / 哪些浏览器），继续下面步骤。`,
    `以下用内置 Cua 桌面工具（list_windows / get_window_state / run_steps / cua_driver）操作桌面；优先使用返回树中的 element_token（run_steps 带 observe={} 时已返回最新观察，不要重复调用 get_window_state）；输入文字使用 type_text / set_value：`,
    `1. 先调用 list_windows(app="Chrome") 查找已有 Chrome 窗口；若有合适窗口则用 get_window_state(pid=..., window_id=..., include_screenshot=true) 观察，若不在扩展页可用 run_steps 打开新标签并进入 "chrome://extensions"；若没有窗口，用 shell 启动 ${status.chromePath ? `"${status.chromePath}"` : "Chrome"} 并传入参数 "chrome://extensions"（或 cua_driver(tool="launch_app")），再用 get_window_state 观察。注意 chrome:// 页面无法用 browser_* 操作，全程用 Cua 桌面工具。`,
    `2. 若右上角「开发者模式」开关未开启，点击其对应 element_token 开启。`,
    `3. 查看列表中是否已有 Nova Chrome（ID ${status.extensionId}）：`,
    `   - 若已有：先核对来源路径是否为 ${status.extensionDir}；一致则直接点该卡片的「重新加载」按钮；不一致（旧位置或损坏）则先点「移除」并确认删除后按下面未安装步骤重新加载。`,
    `   - 若没有：点击「加载未打包的扩展程序 / 加载已解压的扩展程序」，在弹出的文件夹选择对话框中，用 list_windows / get_window_state 定位对话框，向「文件夹:」输入框填入 "${status.extensionDir}" 并点击「选择文件夹」按钮等待扩展加载。`,
    `4. 点击 Nova Chrome 卡片上的「详情 / 详细信息」；若「在无痕模式下启用」开关在可视区域下方，先向下滚动；若该开关未开启，点击开启并等待扩展重连（若已开启切勿重复点击关闭）。`,
    `若第 0 步返回的 extensions 列表中显示 Edge 等其它浏览器也装了该扩展且 outdated 为 true：对每个过期浏览器在其扩展页（如 edge://extensions）按第 2–3 步同样重载或重新加载。`,
    `5. 最后只调用一次 browser_debug(kind="status") 核对：connected === true、incognitoAllowed === true、outdated === false，且 version 等于 "${version}"（有 extensions 列表时每项也等于 "${version}"）。全部满足后立即用一句话汇报结果并结束，严禁再额外截图、用 shell 探测端口或做其他检查；若仍有失败项，仅针对该失败项修正一次后再调用一次 browser_debug(kind="status")，仍不符合则如实报告具体失败项并停止。`,
  ].join("\n"), []);
}

/** 编辑历史用户消息并从该处重新开始：界面立即更新，SDK restore/fork 在后端排队完成后再发送。 */
export async function editUserMessage(itemId: number, text: string, images: PromptImage[] = []) {
  let id = state.currentId;
  if (!id || isSubagentThread(id) || (!text.trim() && images.length === 0)) return;
  await assertThreadBackend(id);
  assertBuiltinPrompt(text, images);
  // 历史分支预览中发生编辑时，先恢复对应快照；随后的 truncate_thread 会自动
  // 从被编辑提示词处截断并创建新分支，无需用户先手动执行时间跳跃。
  if (timeMachineEditTarget?.threadId === id) {
    const target = timeMachineEditTarget;
    timeMachineEditTarget = null;
    const restored = await api.restoreTimeMachineCheckpoint(id, target.checkpointId);
    await refreshThreads();
    await openThread(restored.threadId);
    id = restored.threadId;
  }
  const targetIndex = state.items.findIndex((item) => item.id === itemId);
  const retained = targetIndex < 0 ? state.items : state.items.slice(0, targetIndex);
  // 临时 id 只存在于前端；后端 restore 完成、发出真实 user item 后由快照/事件替换。
  const optimisticId = -Date.now();
  setState(s => {
    s.items = [...retained, { type: "user", id: optimisticId, text, images, ts: Date.now() } as Item];
    s.history = null;
    s.plan = s.proposedPlan = null;
    s.expanded = {};
    s.running[id] = true;
  });
  // 先置 running 再解挂：停止留下的 hold 否则会挡住本轮结束后的队列自动投递。
  // 必须在 running=true 之后释放，避免解挂瞬间把仍停留在队列里的条目立刻发出。
  // 动态导入避免 store ↔ promptQueue 循环依赖。
  const { releasePromptQueue } = await import("./promptQueue");
  releasePromptQueue(id);
  bumpChatScrollToBottom(id);
  // 「停止 → 立刻编辑重发」的竞态：后端 cancel 可能尚未完成，truncate 会被
  // 「会话正在运行」校验拒绝，直接抛错会让这次编辑静默丢失（表现为第一次发送失败）。
  // 短暂重试等 cancel 落地，仍失败才抛出。
  for (let attempt = 0; ; attempt++) {
    try {
      await api.truncateThread(id, itemId, text, images);
      setTimeMachineChangedTick((n) => n + 1);
      break;
    } catch (e) {
      if (attempt >= 10) {
        setState(s => { s.running[id] = false; });
        if (state.currentId === id) await openThread(id);
        throw e;
      }
      await new Promise((r) => setTimeout(r, 300));
      if (state.currentId !== id) return;
    }
  }
}

export async function cancelTurn(stopReason?: string, deleteWork = false, targetThreadId?: string) {
  const id = targetThreadId ?? state.currentId;
  if (!id || isSubagentThread(id)) return;
  optimisticRunningThreads.delete(id);
  await api.cancelTurn(id, stopReason, deleteWork);
  // 部分后端的取消调用会先返回，结束事件稍后才到；主动释放前端忙碌态，
  // 避免停止成功后历史消息仍被 running 门控，必须切换会话才能编辑。
  setState(s => { s.running[id] = false; });
}

export async function respondPermission(requestKey: string, optionId: string) {
  try {
    await api.respondPermission(requestKey, optionId);
  } finally {
    setState(s => { s.permissions = s.permissions.filter(p => p.requestKey !== requestKey); });
  }
}

const pendingDeltas = new Map<number, string>();

/* ponytail: 流式接口不提供逐块 token 数，只能按文本估算；CJK 通常每字约 1 token，
   英文等仍按 4 字符约 1 token。真实总量以最终 usage 为准。 */
const RATE_WINDOW_MS = 500;
/* 单个窗口的瞬时速率只按此权重并入显示值：chunk 边界会让某个 500ms 窗口忽高忽低，
   直接采用会让 tok/s 每半秒大幅摆动。 */
const RATE_SMOOTHING = 0.3;
function estimateOutputTokens(text: string): number {
  const cjk = text.match(/[\u3040-\u30ff\u3400-\u9fff\uac00-\ud7af\uf900-\ufaff]/g)?.length ?? 0;
  return cjk + (text.length - cjk) / 4;
}
const rateWindows = new Map<string, { tokens: number; since: number; tokensPerSec: number }>();
const rateUpdatedAt = new Map<string, number>();
const reportedOutputRates = new Map<string, number>();
export const [outputRates, setOutputRates] = createSignal<Record<string, number>>({});

function trackDeltaRate(threadId: string, text: string) {
  const reported = reportedOutputRates.get(threadId);
  if (reported !== undefined) return;
  const now = performance.now();
  if (text) rateUpdatedAt.set(threadId, now);
  let w = rateWindows.get(threadId);
  if (!w) {
    w = { tokens: 0, since: now, tokensPerSec: 0 };
    rateWindows.set(threadId, w);
  }
  if (now - w.since >= RATE_WINDOW_MS) {
    const inst = w.tokens / ((now - w.since) / 1000);
    // 短段输出之间的空窗口保留上次采样，真正停顿才归零。
    // 归零也必须写 signal，不能在 getter 中用非响应式时钟临时返回 0。
    if (w.tokens > 0) {
      w.tokensPerSec = w.tokensPerSec ? w.tokensPerSec + (inst - w.tokensPerSec) * RATE_SMOOTHING : inst;
    } else if (now - (rateUpdatedAt.get(threadId) ?? now) >= 1_500) {
      w.tokensPerSec = 0;
    }
    w.tokens = 0;
    w.since = now;
    const rounded = Math.round(w.tokensPerSec);
    setOutputRates((rates) =>
      rates[threadId] === rounded ? rates : { ...rates, [threadId]: rounded },
    );
  }
  w.tokens += estimateOutputTokens(text);
}

function publishReportedOutputRate(threadId: string, usage: LiveUsage) {
  const rate = usage.outputTokensPerSec;
  if (rate == null || !Number.isFinite(rate) || rate < 0) return;
  reportedOutputRates.delete(threadId);
  rateWindows.delete(threadId);
  rateUpdatedAt.delete(threadId);
  if (rate > 0) reportedOutputRates.set(threadId, rate);
  const rounded = Math.round(rate);
  setOutputRates(rates => rates[threadId] === rounded ? rates : { ...rates, [threadId]: rounded });
}

/* 实时输出速度（tok/s）：usage 到达前估算，之后采用服务端 token / 模型请求耗时。 */
export function getOutputRate(threadId: string | null | undefined): number {
  const rates = outputRates();
  if (!threadId) return 0;
  return rates[threadId] ?? 0;
}

function clearDeltaRate(threadId: string) {
  reportedOutputRates.delete(threadId);
  rateUpdatedAt.delete(threadId);
  rateWindows.delete(threadId);
  setOutputRates((rates) => {
    if (!(threadId in rates)) return rates;
    const { [threadId]: _dropped, ...rest } = rates;
    return rest;
  });
}
let deltaFlushTimer: number | undefined;
let lastDeltaFlush = 0;
/** delta 合并窗口：足够小保证流式顺滑，配合 leading-edge 让首字几乎即时 */
const DELTA_FLUSH_MS = 33;
const pendingToolItems = new Map<number, Extract<Item, { type: "tool" }>>();
let toolUpdateFlushTimer: number | undefined;
let lastToolUpdateFlush = 0;
/** 工具更新是整条快照；比文本增量稍长的窗口可避免详情高频整块重绘。 */
const TOOL_UPDATE_FLUSH_MS = 50;

function discardPendingDeltas() {
  if (deltaFlushTimer !== undefined) {
    window.clearTimeout(deltaFlushTimer);
    deltaFlushTimer = undefined;
  }
  pendingDeltas.clear();
}

function discardPendingToolUpserts() {
  if (toolUpdateFlushTimer !== undefined) {
    window.clearTimeout(toolUpdateFlushTimer);
    toolUpdateFlushTimer = undefined;
  }
  pendingToolItems.clear();
}

function discardPendingStreamUpdates() {
  discardPendingDeltas();
  discardPendingToolUpserts();
}

function flushPendingDeltas() {
  if (deltaFlushTimer !== undefined) {
    window.clearTimeout(deltaFlushTimer);
    deltaFlushTimer = undefined;
  }
  if (pendingDeltas.size === 0) return;
  lastDeltaFlush = performance.now();
  const deltas = Array.from(pendingDeltas.entries());
  pendingDeltas.clear();
  setState(s => {
    for (const [itemId, text] of deltas) {
      for (let i = s.items.length - 1; i >= 0; i--) {
        const it = s.items[i];
        if (it.id === itemId && "text" in it) {
          it.text += text;
          break;
        }
      }
    }
  });
}

function queueDelta(op: Extract<UpdateOp, { t: "delta" }>) {
  pendingDeltas.set(op.itemId, (pendingDeltas.get(op.itemId) ?? "") + op.text);
  if (deltaFlushTimer !== undefined) return;
  // leading-edge：距上次刷新越久（一轮刚开始）等待越短，首字几乎立即出现；
  // 高频流式时按 DELTA_FLUSH_MS 窗口合并，避免过度重渲染
  const wait = Math.max(0, DELTA_FLUSH_MS - (performance.now() - lastDeltaFlush));
  deltaFlushTimer = window.setTimeout(flushPendingDeltas, wait);
}

const imageProjectionTickets = new WeakMap<Item, object>();
function projectLiveImages(item: Item) {
  const id = state.currentId;
  if (!id) return;
  const request = openThreadRequest;
  const original = snapshot(state.items).find(current => current.id === item.id);
  if (!original) return;
  const ticket = {};
  imageProjectionTickets.set(original, ticket);
  if (item.type !== "user" || !item.images?.some(image => image.mimeType.startsWith("image/") && image.data)) return;
  void api.getThreadItems(id, [item.id]).then(([projected]) => {
    if (state.currentId !== id || request !== openThreadRequest || projected?.type !== "user") return;
    const current = snapshot(state.items);
    const index = current.findIndex(value => value.id === item.id);
    if (index < 0 || current[index] !== original || imageProjectionTickets.get(original) !== ticket) return;
    flush(() => setState(s => { s.items = current.map((value, i) => i === index ? projected : value); }));
    rememberCurrentThreadSnapshot();
  }).catch(error => console.error("Image display projection failed", error));
}

function applyUpsert(item: Item) {
  setState(s => {
    // Read the draft so multiple events in one batch see the preceding updates.
    if (item.type === "turn") {
      if (s.currentId) liveUsageByThread.delete(s.currentId);
      s.liveUsage = null;
    }
    if (item.type === "user") {
      const optimistic = s.items.findIndex(current => current.type === "user" && current.id < 0);
      if (optimistic >= 0) s.items.splice(optimistic, 1);
    }
    const idx = s.items.findIndex(current => current.id === item.id);
    // 完整快照只统计新增输出；工具参数属于模型输出，工具结果/日志不属于。
    if (s.currentId && s.running[s.currentId]) {
      const outputText = (value: Item | undefined): string => {
        if (value?.type === "assistant" || value?.type === "thought") {
          return value.text === "思考中…" ? "" : value.text;
        }
        if (value?.type !== "tool" || value.rawInput == null) return "";
        return typeof value.rawInput === "string" ? value.rawInput : JSON.stringify(value.rawInput) ?? "";
      };
      const previousText = outputText(idx >= 0 ? s.items[idx] : undefined);
      const text = outputText(item);
      const added = text.startsWith(previousText) ? text.slice(previousText.length) : "";
      if (added) trackDeltaRate(s.currentId, added);
    }
    if (idx >= 0) reconcile(item)(s.items[idx]);
    else s.items.push(item);
  });
  if (item.type === "user") {
    const threadId = state.currentId;
    onFlush(() => { if (state.currentId === threadId) projectLiveImages(item); });
  }
}

function flushPendingToolUpserts() {
  if (toolUpdateFlushTimer !== undefined) {
    window.clearTimeout(toolUpdateFlushTimer);
    toolUpdateFlushTimer = undefined;
  }
  if (pendingToolItems.size === 0) return;
  lastToolUpdateFlush = performance.now();
  const items = Array.from(pendingToolItems.values());
  pendingToolItems.clear();
  flush(() => {
    for (const item of items) applyUpsert(item);
  });
}

function queueToolItem(item: Extract<Item, { type: "tool" }>) {
  pendingToolItems.set(item.id, item);
  if (toolUpdateFlushTimer !== undefined) return;
  const wait = Math.max(0, TOOL_UPDATE_FLUSH_MS - (performance.now() - lastToolUpdateFlush));
  toolUpdateFlushTimer = window.setTimeout(flushPendingToolUpserts, wait);
}

function flushPendingStreamUpdates() {
  flush(() => {
    flushPendingDeltas();
    flushPendingToolUpserts();
  });
}

// 非焦点可见分屏列的文本增量批处理，避免每个 chunk 都触发 store 写放大。
const pendingPaneDeltas = new Map<string, Map<number, string>>();
let paneDeltaFlushTimer: number | undefined;

function flushPendingPaneDeltas(onlyThreadId?: string) {
  if (!onlyThreadId && paneDeltaFlushTimer !== undefined) {
    window.clearTimeout(paneDeltaFlushTimer);
    paneDeltaFlushTimer = undefined;
  }
  if (pendingPaneDeltas.size === 0) return;
  const batches: Array<[string, Array<[number, string]>]> = [];
  if (onlyThreadId) {
    const map = pendingPaneDeltas.get(onlyThreadId);
    if (!map || map.size === 0) return;
    batches.push([onlyThreadId, Array.from(map.entries())]);
    pendingPaneDeltas.delete(onlyThreadId);
  } else {
    for (const [tid, map] of pendingPaneDeltas.entries()) {
      if (map.size > 0) batches.push([tid, Array.from(map.entries())]);
    }
    pendingPaneDeltas.clear();
  }
  if (batches.length === 0) return;
  setPaneThreads(s => {
    for (const [tid, entries] of batches) {
      const pane = s[tid];
      if (!pane) continue;
      for (const [itemId, text] of entries) {
        for (let i = pane.items.length - 1; i >= 0; i--) {
          const it = pane.items[i];
          if (it.id === itemId && "text" in it) {
            it.text += text;
            break;
          }
        }
      }
    }
  });
}

function queuePaneDelta(threadId: string, op: Extract<UpdateOp, { t: "delta" }>) {
  let map = pendingPaneDeltas.get(threadId);
  if (!map) {
    map = new Map<number, string>();
    pendingPaneDeltas.set(threadId, map);
  }
  map.set(op.itemId, (map.get(op.itemId) ?? "") + op.text);
  if (paneDeltaFlushTimer !== undefined) return;
  paneDeltaFlushTimer = window.setTimeout(() => flushPendingPaneDeltas(), DELTA_FLUSH_MS);
}

// Late advisor formatting may arrive after another turn starts. Never append a
// missing historical row or replay completion, usage, output-rate or unread effects.
function attachAdvisorPresentation(items: Item[], incoming: Item) {
  if (incoming.type !== "turn" || incoming.stopReason !== "end_turn" || !incoming.turnInstanceId ||
      incoming.advisorReply?.turnInstanceId !== incoming.turnInstanceId) return;
  const existing = items.find(row => row.id === incoming.id);
  if (existing?.type === "turn" && existing.stopReason === "end_turn" && existing.ts === incoming.ts &&
      existing.turnInstanceId === incoming.turnInstanceId) existing.advisorReply = incoming.advisorReply;
}

function applyPaneOp(threadId: string, op: UpdateOp) {
  const pane = paneThreads[threadId];
  if (!pane) return;
  if (op.t === "upsert" && op.presentationOnly) {
    if (!pane.loadingThread) setPaneThreads(s => { if (s[threadId]) attachAdvisorPresentation(s[threadId].items, op.item); });
    return;
  }
  if (op.t === "usage") {
    setPaneThreads(s => { if (s[threadId]) s[threadId].liveUsage = op.usage; });
    return;
  }
  if (op.t === "plan") {
    flushPendingPaneDeltas(threadId);
    setPaneThreads(s => { if (s[threadId]) s[threadId].plan = op.plan; });
    return;
  }
  if (op.t === "proposed_plan") {
    flushPendingPaneDeltas(threadId);
    setPaneThreads(s => { if (s[threadId]) s[threadId].proposedPlan = op.text; });
    return;
  }
  if (op.t === "mode") {
    flushPendingPaneDeltas(threadId);
    const mode = normalizeUnifiedMode(op.mode) ?? "build";
    setPaneThreads(s => { if (s[threadId]) s[threadId].mode = mode; });
    return;
  }
  if (pane.loadingThread || pane.history?.after) return;
  if (op.t === "delta") {
    queuePaneDelta(threadId, op);
    return;
  }
  flushPendingPaneDeltas(threadId);
  if (op.t === "remove") {
    setPaneThreads(s => {
      if (s[threadId]) s[threadId].items = s[threadId].items.filter(item => item.id !== op.itemId);
    });
    return;
  }
  const item = op.item;
  setPaneThreads(s => {
    const draft = s[threadId];
    if (!draft) return;
    if (item.type === "turn") {
      liveUsageByThread.delete(threadId);
      draft.liveUsage = null;
    }
    if (item.type === "user") {
      const optimistic = draft.items.findIndex(current => current.type === "user" && current.id < 0);
      if (optimistic >= 0) draft.items.splice(optimistic, 1);
    }
    const idx = draft.items.findIndex(current => current.id === item.id);
    if (idx >= 0) reconcile(item)(draft.items[idx]);
    else draft.items.push(item);
  });
}

function applyOp(op: UpdateOp) {
  if (op.t === "upsert" && op.presentationOnly) {
    // The live listener defers this while loading; replay runs against the newly installed snapshot.
    setState(s => { attachAdvisorPresentation(s.items, op.item); });
    return;
  }
  if (op.t === "usage") {
    // 本轮进行中的实时累计用量；按会话缓存，切换回来无需等待下一次工具/usage 事件。
    if (state.currentId) liveUsageByThread.set(state.currentId, op.usage);
    setState(s => { s.liveUsage = op.usage; });
    return;
  }
  if (op.t === "plan") {
    flushPendingStreamUpdates();
    setState(s => { s.plan = op.plan; });
    return;
  }
  if (op.t === "proposed_plan") {
    flushPendingStreamUpdates();
    setState(s => { s.proposedPlan = op.text; });
    return;
  }
  if (op.t === "mode") {
    flushPendingStreamUpdates();
    // 后端偶发上报原生 id（bypass/agent/plan…），一律归一成 Build
    const mode = normalizeUnifiedMode(op.mode) ?? "build";
    setState(s => { s.mode = mode; });
    lastUsed.setMode(state.agentKind, mode);
    return;
  }
  // A historical window and the live tail may be far apart; never append across that gap.
  if (state.history?.owner === state.currentId && state.history?.after) return;
  if (op.t === "delta") {
    queueDelta(op);
    return;
  }
  if (op.t === "remove") {
    flushPendingStreamUpdates();
    setState(s => { s.items = s.items.filter(item => item.id !== op.itemId); });
    return;
  }
  // upsert
  if (op.item.type === "tool") {
    queueToolItem(op.item);
    if (op.item.status !== "pending" && op.item.status !== "in_progress") {
      flushPendingStreamUpdates();
    }
    return;
  }
  flushPendingStreamUpdates();
  applyUpsert(op.item);
}

/**
 * 轮次收尾后的兜底校准：推流被门控、加载窗口内被丢弃、或某条增量事件没落地时，
 * 界面会留下一直转圈的工具卡和缺失的结论，而 running 收尾事件照样到达。
 * 收尾时取一次后端快照补齐，等价于用户手动重新点开一次会话。
 */
async function resyncFinishedTurn(threadId: string) {
  if (threadId !== state.currentId || state.loadingThread) {
    // 不在前台或正在加载：打开会话时拿到的快照已经盖住这段，不必再排队。
    lostStreamOps.delete(threadId);
    return;
  }
  lostStreamOps.delete(threadId);
  const request = openThreadRequest;
  try {
    const thread = await api.getThreadView(threadId);
    if (
      request !== openThreadRequest ||
      state.currentId !== threadId ||
      state.running[threadId]
    ) return;
    // 快照晚于这些增量落库，直接丢弃未刷出的批次，避免旧值盖回新快照。
    discardPendingStreamUpdates();
    rememberThreadSnapshot(thread);
    showThreadSnapshot(thread, false, true);
  } catch (error) {
    console.error("Turn end resync failed", error);
  }
}

// 每个会话的推流序号基线；与后端的 stream_seq 对不上说明中间丢了增量。
const streamSeqByThread = new Map<string, number>();
// 本轮已经漏过增量的会话：轮次收尾事件即使先到，也要补一次快照。
const lostStreamOps = new Set<string>();
let streamResyncTimer: number | undefined;

/** 推流序号跳号：不猜丢的是哪一条，轮次结束后补一次快照（不等用户手动重开会话）。 */
function noteStreamSeq(threadId: string, seq: number) {
  const last = streamSeqByThread.get(threadId);
  streamSeqByThread.set(threadId, seq);
  if (last === undefined || seq <= last + 1 || lostStreamOps.has(threadId)) return;
  lostStreamOps.add(threadId);
  setState(s => {
    s.logs.push(`[推流] 会话 ${threadId.slice(0, 8)} 跳过 ${seq - last - 1} 条增量，本轮收尾时补快照`);
    if (s.logs.length > 500) s.logs.splice(0, s.logs.length - 500);
  });
  if (threadId !== state.currentId || state.running[threadId]) return;
  // 与收尾校准合并：同一次丢包产生的多条跳号只取一次快照。
  if (streamResyncTimer !== undefined) return;
  streamResyncTimer = window.setTimeout(() => {
    streamResyncTimer = undefined;
    if (state.currentId) void resyncFinishedTurn(state.currentId);
  }, 300);
}

let initialized = false;

type OptionsEvent =
  | ModelOptions
  | {
      agentKind: AgentKind;
      options: ModelOptions;
    };

function firstString(...values: unknown[]): string | undefined {
  return values.find((v): v is string => typeof v === "string");
}

function normalizeSlashCommand(raw: unknown): SlashCommand | null {
  if (typeof raw === "string") {
    const name = raw.replace(/^\/+/, "").trim();
    return name ? { name } : null;
  }
  if (!raw || typeof raw !== "object") return null;
  const obj = raw as Record<string, unknown>;
  const name = firstString(obj.name, obj.command, obj.id, obj.title) ?? "";
  const cleanName = name.replace(/^\/+/, "").trim();
  if (!cleanName) return null;
  const description = firstString(obj.description, obj.summary);
  const kind = firstString(obj.kind, obj.type);
  const input = firstString(obj.input, obj.insertText);
  return { name: cleanName, description, kind, input };
}

function normalizeSlashCommands(commands: unknown): SlashCommand[] {
  const values = Array.isArray(commands) ? commands : [];
  return values
    .map(normalizeSlashCommand)
    .filter((c): c is SlashCommand => !!c);
}

export async function refreshSlashCommands(agentKind: AgentKind) {
  if (!isSupportedAgentKind(agentKind)) return;
  try {
    const commands = await api.getSlashCommands(agentKind);
    const list = normalizeSlashCommands(commands);
    setState(s => { s.slashCommands[agentKind] = list; });
  } catch (err) {
    console.warn(`拉取 ${agentKind} 斜杠命令失败`, err);
  }
}

/** 从当前或指定会话移出一条已追加的团队 skill（只改本会话，不动中转站缓存）。 */
export async function removeCurrentThreadTeamSkill(name: string, targetThreadId?: string) {
  const id = targetThreadId ?? state.currentId;
  if (!id) return;
  try {
    const names = await api.removeThreadTeamSkill(id, name);
    const cached = threadSnapshots.peek(id);
    if (cached) threadSnapshots.replace(id, { ...cached, teamSkills: names });
    if (state.currentId === id) setState(s => { s.teamSkills = names; });
    if (paneThreads[id]) setPaneThreads(s => { if (s[id]) s[id].teamSkills = names; });
  } catch (err) {
    showToast(`移除团队 skill 失败：${String(err)}`, 5000);
  }
}

/** 升级重启的会话恢复是否已有结论（恢复完成或确认无需恢复）。启动签名据此等待目标视图稳定。 */
export const [restoreSettled, setRestoreSettled] = createSignal(false);

/**
 * 把后端/对端推送的 settings 纯向下应用。
 * 不反向调任何写命令：否则 A、B 两机来回推送会形成回环。
 */
function applySettingsFromBackend(settings: Settings) {
  setState(s => {
    s.settings = settings;
    s.connected = settings.lyraEnabled !== false;
  });
  // 收藏模型：settings.json 是可靠存储，localStorage 只做即时兜底。
  const favorites = Array.isArray(settings.modelFavorites) ? settings.modelFavorites : [];
  setModelFavoriteIds(favorites);
  try { localStorage.setItem(MODEL_FAVORITES_KEY, JSON.stringify(favorites)); } catch { /* 存储不可用。 */ }
  const selected = pendingTheme ?? settings.theme;
  if (isThemePref(selected)) {
    // 专属主题可见性同样按当前 token 兜底，避免对端主题在无权时生效。
    const safeTheme: ThemePref = canAccessTheme(selected, settings.relayToken) ? selected : "ink-dark";
    if (safeTheme !== state.theme) applyThemeLocal(safeTheme);
  }
  if (settings.workspaceLayout) applyWorkspaceLayoutFromBackend(settings.workspaceLayout);
  if (!settings.headlessBrowserEnabled) clearPendingWorkspaceBrowsers();

}

// 文件侧栏全局偏好：拖动/切换会高频触发，防抖后只发 patch。
let workspaceLayoutPersistTimer: ReturnType<typeof setTimeout> | undefined;
registerWorkspaceLayoutPersist(prefs => {
  if (workspaceLayoutPersistTimer !== undefined) clearTimeout(workspaceLayoutPersistTimer);
  workspaceLayoutPersistTimer = setTimeout(() => {
    workspaceLayoutPersistTimer = undefined;
    void api.patchUiPreferences({ workspaceLayout: prefs }).catch(error => {
      showToast(`保存文件侧栏偏好失败：${String(error)}`);
    });
  }, 200);
});

export async function initStore() {
  if (initialized) return;
  initialized = true;
  await migrateLocalModelSelections();
  // 无新消息也结算采样窗口：首块及时显示，工具执行/等待期间归零。
  setInterval(() => {
    for (const threadId of rateWindows.keys()) {
      if (state.running[threadId]) trackDeltaRate(threadId, "");
      else clearDeltaRate(threadId);
    }
  }, RATE_WINDOW_MS);

  // 必须先监听模型更新，再读取 settings 触发 ensureModelOptions；否则缓存命中后的后台
  // 重验可能在其余监听串行注册期间完成，磁盘已更新但当前窗口仍停在旧列表。
  await listen<OptionsEvent>("acp:options", (e) => {
    const payload = e.payload;
    if ("options" in payload && "agentKind" in payload && (payload.agentKind === "antigravity" || isSupportedAgentKind(payload.agentKind))) {
      setModelOptions(payload.agentKind, payload.options);
      syncLyraConfigDefaultModel(payload.agentKind, payload.options);
      const model = lastUsed.model(payload.agentKind);
      const name = modelChoices(payload.agentKind).find((c) => c.value === model)?.name;
      if (model && name) lastUsed.setModelName(payload.agentKind, name);
    }
  });

  // settings 是本地快照且不依赖事件监听：先并行拉取并尽快写进 store。
  // 后面的 listen 仍照常尽早注册；但不会再因为逐个 await listen 而拖慢设置页回显。
  //
  // settings:changed 必须先于 getSettings() 注册：否则拉取期间发生的修改会被旧快照盖回去。
  let settingsEventSeq = 0;
  const cancelSettingsWatch = listen<Settings>("settings:changed", (e) => {
    settingsEventSeq += 1;
    applySettingsFromBackend(e.payload);
  });
  const settingsReady = api.getSettings().then((settings) => {
    // 拉取期间已经收到更整的事件：不要用旧快照覆盖。
    const stale = settingsEventSeq > 0;
    let resolvedSettings = settings;
    if (isStarlinkActive()) {
      // 目标机的收藏就是唯一真相：绝不能把本机隔离存储里的旧收藏合并写回去，
      // 否则目标机上已经取消的收藏会被复活。
      setModelFavoriteIds(settings.modelFavorites ?? []);
    } else {
      // Rust migrates settings; bootstrap migrates localStorage. Preserve both sources,
      // including unmapped favorites, rather than overwriting the latter with settings.
      const favorites = [...new Set([...settings.modelFavorites, ...modelFavoriteIds()])];
      setModelFavoriteIds(favorites);
      if (!localModelMigrationFailed) localStorage.setItem(MODEL_FAVORITES_KEY, JSON.stringify(favorites));
      if (!localModelMigrationFailed && JSON.stringify(favorites) !== JSON.stringify(settings.modelFavorites)) {
        resolvedSettings = { ...settings, modelFavorites: favorites };
        void api.patchUiPreferences({ modelFavorites: favorites }).catch(error => {
          showToast(`模型收藏保存失败，本地副本已保留：${String(error)}`, 10_000);
        });
      }
    }
    const preferredAgent = lastUsed.agentKind();
    const initialAgent = !isSupportedAgentKind(preferredAgent) || agentEnabled(resolvedSettings, preferredAgent)
      ? preferredAgent
      : (ALL_AGENT_KINDS.find((kind) => agentEnabled(resolvedSettings, kind)) ?? preferredAgent);
    if (stale) {
      // 已有更新的事件落地了：只补选后端，不动 settings 与主题。
      setState(s => { s.agentKind = initialAgent; });
      void ensureModelOptions(initialAgent);
      return { settings: resolvedSettings, initialAgent, stale };
    }
    setState(s => { s.settings = resolvedSettings; s.agentKind = initialAgent; });
    // 文件侧栏偏好：后端有值就以它为谁；首次升级时把本地非默认值迁移上去。
    if (resolvedSettings.workspaceLayout) {
      applyWorkspaceLayoutFromBackend(resolvedSettings.workspaceLayout);
    } else if (!isStarlinkActive()) {
      const local = getWorkspaceLayoutPrefs();
      const isDefault = local.widthRatio === null && local.minimap && local.softWrap && local.mode === "files";
      if (!isDefault) void api.patchUiPreferences({ workspaceLayout: local }).catch(() => {});
    }
    const targetTheme = pendingTheme ?? (isThemePref(resolvedSettings.theme) ? resolvedSettings.theme : state.theme);
    const safeTheme: ThemePref = canAccessTheme(targetTheme, resolvedSettings.relayToken)
      ? targetTheme
      : "ink-dark";
    if (safeTheme !== state.theme) applyThemeLocal(safeTheme);
    // 只有专属可见性降级才需写回，旧的启动快照不能覆盖正在保存的主题。
    if (safeTheme !== targetTheme && isThemePref(resolvedSettings.theme)) void persistThemeToBackend(safeTheme);
    syncSimpleModeServerScenes(state.modelOptions.lyra);
    void ensureModelOptions(initialAgent);
    return { settings: resolvedSettings, initialAgent };
  }).catch((error: unknown) => {
    // 设置读取失败也不能让窗口永久隐藏；此时沿用 localStorage 的首帧主题。
    setRestoreSettled(true);
    void api.showMainWindow().catch(() => {});
    return { error };
  });
  void cancelSettingsWatch.catch(() => {});
  // 各监听互不依赖：并发注册，全部就绪后再读取会话快照，避免遗漏状态事件。
  await Promise.all([
    listen<{ threadId: string; seq?: number; op?: UpdateOp; ops?: UpdateOp[] }>("acp:update", (e) => {
      const ops = e.payload.ops ?? (e.payload.op ? [e.payload.op] : []);
      // 跳号说明中间有增量没到（被门控或丢失）；acp:turn 不走这条通道，
      // 所以界面可能停在转圈的工具卡和缺失的结论上，需要主动补快照。
      if (typeof e.payload.seq === "number") noteStreamSeq(e.payload.threadId, e.payload.seq);
      // 后台会话的 usage 也要保留；否则切回运行中的会话会先显示 0，直到下一次上报。
      for (const op of ops) {
        if (op.t === "usage") {
          liveUsageByThread.set(e.payload.threadId, op.usage);
          publishReportedOutputRate(e.payload.threadId, op.usage);
        }
        else if (op.t === "delta") trackDeltaRate(e.payload.threadId, op.text);
        else if (op.t === "upsert" && !op.presentationOnly && op.item.type === "turn") liveUsageByThread.delete(e.payload.threadId);
        else if (op.t === "upsert" && op.item.type === "user") setUnreadTurns(e.payload.threadId, 0);
      }
      if (e.payload.threadId !== state.currentId) {
        const bgId = e.payload.threadId;
        if (paneThreads[bgId]) {
          if (ops.length > 1) {
            flush(() => {
              for (const op of ops) applyPaneOp(bgId, op);
            });
          } else if (ops[0]) {
            applyPaneOp(bgId, ops[0]);
          }
          return;
        }
        if (threadSnapshots.has(bgId)) staleThreadSnapshots.add(bgId);
        return;
      }
      // 切换会话加载快照期间忽略增量：此刻 items 还是旧会话的，getThread 快照会包含
      // 已落库的全部内容，加载完成（loadingThread=false）后再应用后续实时增量。
      // mode / proposed_plan / plan 是低频关键状态，加载中也要应用，否则 agent 切到 Plan
      // 时选择器与「实施此计划」按钮会对不齐。
      const apply = (op: UpdateOp) => {
        if (snapshotToolUpdates?.threadId === e.payload.threadId) {
          if (op.t === "upsert" && op.presentationOnly) {
            const item = op.item;
            if (item.type === "turn" && item.turnInstanceId && item.advisorReply?.turnInstanceId === item.turnInstanceId) {
              snapshotToolUpdates.presentations.set(`${item.id}:${item.ts}:${item.turnInstanceId}`, item);
            }
          } else if (op.t === "upsert") {
            snapshotToolUpdates.items.set(op.item.id, op.item);
            snapshotToolUpdates.deltaVersions.delete(op.item.id);
            snapshotToolUpdates.removed.delete(op.item.id);
          } else if (op.t === "delta") {
            const versions = snapshotToolUpdates.deltaVersions;
            versions.set(op.itemId, ++snapshotToolUpdates.version);
          } else if (op.t === "remove") {
            snapshotToolUpdates.removed.add(op.itemId);
            for (const [key, item] of snapshotToolUpdates.presentations) if (item.id === op.itemId) {
              snapshotToolUpdates.presentations.delete(key);
            }
            snapshotToolUpdates.items.delete(op.itemId);
            snapshotToolUpdates.deltaVersions.delete(op.itemId);
          }
        }
        if (
          state.loadingThread &&
          op.t !== "mode" &&
          op.t !== "proposed_plan" &&
          op.t !== "plan"
        ) {
          return;
        }
        applyOp(op);
      };
      if (ops.length > 1) {
        flush(() => {
          for (const op of ops) apply(op);
        });
      } else if (ops[0]) {
        apply(ops[0]);
      }
    }),

    listen<{ threadId: string; cwd: string }>("thread:cwd-changed", (e) => {
      const { threadId, cwd } = e.payload;
      patchThreadSnapshotMeta(threadId, { cwd });
      setState(s => { for (const thread of s.threads) if (thread.id === threadId) thread.cwd = cwd; });
      if (state.currentId === threadId) setState(s => { s.cwd = cwd; });
      if (paneThreads[threadId]) setPaneThreads(s => { if (s[threadId]) s[threadId].cwd = cwd; });
    }),

    listen<TurnEvent>("acp:turn", (e) => {
      const threadId = e.payload.threadId;
      const isTerminal = !!state.threads.find((thread) => thread.id === threadId)?.terminalThread;
      const wasRunning = !!state.running[threadId];
      runningEventVersions.set(threadId, (runningEventVersions.get(threadId) ?? 0) + 1);
      optimisticRunningThreads.delete(threadId);
      setState(s => { s.running[threadId] = e.payload.running; });
      if (!isTerminal && threadId !== state.currentId && !paneThreads[threadId] && threadSnapshots.has(threadId)) {
        staleThreadSnapshots.add(threadId);
      }
      if (e.payload.running) {
        // 只在新一轮开始时丢弃上一轮残留；重复 running 事件不能覆盖本轮已收到的 usage。
        if (!wasRunning) {
          liveUsageByThread.delete(threadId);
          clearDeltaRate(threadId);
          if (threadId === state.currentId) setState(s => { s.liveUsage = null; });
          if (paneThreads[threadId]) setPaneThreads(s => { if (s[threadId]) s[threadId].liveUsage = null; });
        }
        // 非 store.sendPrompt 入口（远程、后台重发等）开始 turn 时，重新挂上 Fire 跟踪。
        resumeFireRelay(e.payload.threadId);
      } else {
        // 轮次收尾（正常或出错）且该会话在任何分屏均未打开 → 标记未读，提醒回看结论或错误；
        // 与后端 notify_done 的分类一致，只有用户主动取消不算未读。
        const manuallyInterrupted =
          e.payload.stopReason === "cancelled" || e.payload.stopReason === "force_cancelled";
        if (!manuallyInterrupted && !isThreadVisibleInAnyPane(threadId)) {
          setUnreadTurns(threadId, (state.unreadTurns[threadId] ?? 0) + 1);
        }
        // 轮次结束的兜底清理：正常路径下 Turn upsert 已清零，这里覆盖异常收尾。
        liveUsageByThread.delete(threadId);
        clearDeltaRate(threadId);
        if (threadId === state.currentId) setState(s => { s.liveUsage = null; });
        if (paneThreads[threadId]) setPaneThreads(s => { if (s[threadId]) s[threadId].liveUsage = null; });
        if (isTerminal) return;
        if (pendingSetupConfigRefresh.delete(threadId)) {
          void api.refreshLyraConfig().catch((error) =>
            console.error("Refresh Lyra config after /setup failed", error),
          );
        }
        if (fireRelaySteps.has(e.payload.threadId)) {
          const reason = e.payload.stopReason;
          const manuallyInterrupted = reason === "cancelled" || reason === "force_cancelled";
          const completedNormally = reason === "end_turn" || reason === "max_turn_requests";
          // 只有明确正常收尾才进入判断。网络、进程或模型错误均暂停在当前阶段，
          // 用户补充提示或发送“继续”后，会从这一阶段恢复完整 Fire 流程。
          const action = completedNormally
            ? advanceFireRelay(e.payload.threadId)
            : suspendFireRelay(e.payload.threadId, manuallyInterrupted);
          void action.catch((error) => console.error("Fire relay failed", error));
        }
        if (
          e.payload.threadId === state.currentId &&
          state.items.some((item) => item.id < 0)
        ) {
          // 后台 restore 被取消或自动重发失败：清掉尚未落库的乐观消息。
          void openThread(e.payload.threadId, { viewOnly: true });
        } else if (wasRunning) {
          // 收尾包（工具完成 + Turn 项）已经落到界面上就不必再拉快照：正常每轮零额外 IPC。
          // 只有序号跳号，或当前会话没收到收尾项（含后端 error 收尾）才补一次对账。
          if (
            threadId === state.currentId &&
            !lostStreamOps.has(threadId) &&
            state.items.at(-1)?.type === "turn"
          ) {
            lostStreamOps.delete(threadId);
          } else if (paneThreads[threadId]) {
            const paneTail = paneThreads[threadId].items.at(-1);
            if (!lostStreamOps.has(threadId) && paneTail?.type === "turn") {
              lostStreamOps.delete(threadId);
            } else {
              lostStreamOps.delete(threadId);
              void hydrateBackgroundPaneThread(threadId, true);
            }
          } else {
            void resyncFinishedTurn(threadId);
          }
        }
      }
    }),

    listen<{ threadId: string; text: string }>("fire:start", (e) => {
      void handleFireStart(e.payload.threadId, e.payload.text).catch((error) =>
        console.error("Fire start failed", error),
      );
    }),

    listen<{ threadId: string; text: string; images?: PromptImage[]; restored?: boolean }>(
      "remote-prompt:dispatch",
      (e) => {
        const { threadId, text, images = [], restored } = e.payload;
        // 编辑时已显示乐观消息；统一发送入口会重新创建，先移除旧项避免重复。
        if (restored && state.currentId === threadId) {
          setState(s => { s.items = s.items.filter(item => item.id >= 0); });
        }
        void sendPromptTo(threadId, text, images).catch((error) => {
          if (restored && threadId) setState(s => { s.running[threadId] = false; });
          showToast(`${restored ? "编辑后重新发送" : "消息发送"}失败：${String(error)}`);
          console.error("Prompt dispatch failed", error);
        });
      },
    ),

    listen<{
      threadId: string;
      cwd?: string;
      payload: string;
      text?: string;
      nativeImagePaths?: string[];
      fallbackPaths?: string[];
    }>(
      "remote-terminal:send",
      (e) => {
        // Starlink 下这条指令由目标机后端自己广播，前端再执行一次会双端重复打字。
        if (isStarlinkActive()) return;
        const { threadId, cwd, payload, text, nativeImagePaths, fallbackPaths } = e.payload;
        const resolvedCwd = cwd || state.threads.find((t) => t.id === threadId)?.cwd || "";
        const attachments =
          (nativeImagePaths?.length ?? 0) > 0 || (fallbackPaths?.length ?? 0) > 0
            ? {
                text: text ?? "",
                nativeImagePaths: nativeImagePaths ?? [],
                fallbackPaths: fallbackPaths ?? [],
              }
            : undefined;
        void dispatchRemoteTerminalSend(
          threadId,
          resolvedCwd,
          payload,
          state.settings?.terminalFontSize,
          attachments,
        ).catch((error) => {
          showToast(`远程终端发送失败：${String(error)}`);
          console.error("Remote terminal dispatch failed", error);
        });
      },
    ),

    listen<{ threadId: string }>(
      "remote-terminal:cancel",
      (e) => {
        if (isStarlinkActive()) return;
        void dispatchRemoteTerminalCancel(e.payload.threadId).then((ok) => {
          if (!ok) showToast("CLI 终端未运行，无法中断");
        }).catch((error) => {
          showToast(`远程停止 CLI 失败：${String(error)}`);
          console.error("Remote terminal cancel failed", error);
        });
      },
    ),

    listen<{ threadId: string; askId: string; skip?: boolean; submissions?: AgyAskSubmissionItem[] }>(
      "remote-terminal:ask",
      (e) => {
        if (isStarlinkActive()) return;
        const { threadId, askId, skip, submissions } = e.payload;
        void dispatchRemoteTerminalAsk(threadId, askId, !!skip, submissions ?? []).then((ok) => {
          if (!ok) showToast("反重力提问已失效或终端未就绪");
        }).catch((error) => {
          showToast(`远程响应反重力提问失败：${String(error)}`);
          console.error("Remote terminal ask failed", error);
        });
      },
    ),

    listen<PermissionRequest>("acp:permission", (e) => {
      setState(s => { s.permissions.push(e.payload); });
    }),

    listen<{ requestKey: string }>("acp:permission-resolved", (e) => {
      setState(s => { s.permissions = s.permissions.filter(p => p.requestKey !== e.payload.requestKey); });
    }),

    listen<ChromeExtLiveStatus>("browser:ext-status", (e) => {
      if (e.payload && typeof e.payload.connected === "boolean") {
        setChromeExtStatus(e.payload);
      }
    }),

    // 后端可用性只用于设置页的 CLI 缺失提示；选择器是否展示完全由启用开关决定。
    listen<{ availability: Record<string, boolean> }>("backends:availability", (e) => {
      setState(s => { reconcile(e.payload.availability ?? {})(s.backendAvailability); });
    }),

    listen<AntigravityAccountsSnapshot>("acp:antigravity-accounts", (e) => {
      setState(s => { s.antigravityAccounts = e.payload; });
    }),

    listen<AntigravityQuotaSnapshot | null>("acp:antigravity-quota", (e) => {
      const payload = e.payload ?? null;
      setState(s => {
        if (!payload) {
          s.antigravityQuota = null;
          s.antigravityQuotaError = null;
          s.antigravityQuotaByAccount = {};
          s.antigravityQuotaErrorByAccount = {};
          return;
        }
        if (payload.accountId) {
          s.antigravityQuotaByAccount[payload.accountId] = payload;
          s.antigravityQuotaErrorByAccount[payload.accountId] = null;
          s.antigravityQuotaLoadingByAccount[payload.accountId] = false;
        }
        if (!payload.accountId || payload.accountId === s.antigravityAccounts?.activeAccountId) {
          s.antigravityQuota = payload;
          s.antigravityQuotaError = null;
          s.antigravityQuotaLoading = false;
        }
      });
    }),

    listen<CodexAccountsSnapshot>("acp:codex-accounts", (e) => {
      setState(s => { s.codexAccounts = e.payload; });
    }),

    listen<CodexQuotaSnapshot | null>("acp:codex-quota", (e) => {
      const payload = e.payload ?? null;
      setState(s => {
        if (!payload) {
          s.codexQuota = null;
          s.codexQuotaError = null;
          s.codexQuotaByAccount = {};
          s.codexQuotaErrorByAccount = {};
          return;
        }
        if (payload.accountId) {
          s.codexQuotaByAccount[payload.accountId] = payload;
          s.codexQuotaErrorByAccount[payload.accountId] = null;
          s.codexQuotaLoadingByAccount[payload.accountId] = false;
        }
        if (!payload.accountId || payload.accountId === s.codexAccounts?.activeAccountId) {
          s.codexQuota = payload;
          s.codexQuotaError = null;
          s.codexQuotaLoading = false;
        }
      });
    }),

    listen<string>("acp:log", (e) => {
      setState(s => {
        s.logs.push(e.payload);
        if (s.logs.length > 500) s.logs.splice(0, s.logs.length - 500);
      });
    }),

    // 自动更新：检测 + 静默下载暂存改由后端 tokio 定时器负责（每 10 分钟，不只启动时），
    // 避免 WebView 计时器在窗口最小化/隐藏时被节流，导致「只有启动才检测、角标不出现」。
    // 前端只负责响应事件并展示角标。
    listen<UpdateProgress>("update:progress", (e) => {
      setState(s => {
        if (s.updateProgress) reconcile(e.payload)(s.updateProgress);
        else s.updateProgress = e.payload;
        if (e.payload.isDelta === false && s.update?.isDelta) {
          s.update.isDelta = false;
          if (s.update.fullSize != null) s.update.size = s.update.fullSize;
        }
      });
    }),
    // 后端暂存就绪 → 显示左上角「可更新」角标，并填充更新弹窗信息
    listen<UpdateInfo>("update:available", (e) => {
      setState(s => {
        const next = { ...e.payload, staged: true };
        if (s.update) reconcile(next)(s.update);
        else s.update = next;
        s.updateStaging = false;
        s.updateProgress = null;
      });
    }),
    // 空闲（无会话/无任务）+ 新版本已下载好 → 后端主动请求弹窗，让用户选择是否现在更新
    listen<UpdateInfo>("update:prompt", (e) => {
      setState(s => {
        const next = { ...e.payload, staged: true };
        if (s.update) reconcile(next)(s.update);
        else s.update = next;
        s.updateStaging = false;
        s.updateProgress = null;
      });
      setState(s => { s.updatePromptAt = Date.now(); });
    }),

    listen<{ threadId: string; dreaming: boolean }>("lyra:memory-dream", (e) => {
      const { threadId, dreaming } = e.payload;
      if (!threadId) return;
      setState(s => { s.dreaming[threadId] = !!dreaming; });
    }),

    // 后台会话不抢当前画面，切回时再打开它的浏览器页。
    listen<{ threadId: string }>("headless:opened", (e) => {
      const threadId = e.payload?.threadId;
      if (!threadId) return;
      void settingsReady.then(() => {
        if (state.settings?.headlessBrowserEnabled) openWorkspaceBrowser(threadId, state.currentId);
      });
    }),

    listen<{ threadId: string }>("threads:title-generated", (e) => {
      const id = e.payload.threadId;
      setState(s => { s.titleTyping[id] = true; });
      window.setTimeout(() => {
        setState(s => { s.titleTyping[id] = false; });
      }, 3000);
    }),

    // 场景备用模型的顺序已调整：同步本地设置，避免之后保存设置时回写旧顺序。
    listen<SceneModels>("settings:scene-models", (event) => {
      if (state.settings) setState(s => { if (s.settings) s.settings.sceneModels = event.payload; });
    }),

    listen("threads:changed", () => {
      // 标题可能由首条消息生成：直接用列表 meta 同步，不再 getThread 全量拉当前会话
      // （那会把整段历史 items 走一遍 IPC 序列化，长会话时每轮结束都白搬几 MB）
      void refreshThreads().then(() => {
        const id = state.currentId;
        if (id) {
          const meta = state.threads.find((t) => t.id === id);
          if (meta) {
            if (meta.title !== state.title) setState(s => { s.title = meta.title; });
            syncThreadAgentFromMeta(meta);
          }
        }
        // 同步非焦点可见分屏列的标题/模型元数据
        for (const paneId of Object.keys(paneThreads)) {
          const meta = state.threads.find((t) => t.id === paneId);
          if (!meta) continue;
          const pane = paneThreads[paneId];
          if (pane && (pane.title !== meta.title || pane.agentKind !== meta.agentKind || pane.model !== (meta.model ?? ""))) {
            setPaneThreads(s => {
              if (s[paneId]) {
                s[paneId].title = meta.title;
                s[paneId].agentKind = meta.agentKind;
                s[paneId].model = meta.model ?? "";
              }
            });
          }
        }
      });
      // 项目列表由后端合并会话目录生成，会话增删后同步刷新
      void refreshProjects();
    }),

    // worktree 删除等操作导致项目列表变化
    listen("projects:changed", () => {
      void refreshProjects();
    }),

    // 漫游目录改动（另一台机器或设置页提交）同步到本窗口
    listen<string[]>("roaming:changed", (e) => {
      if (Array.isArray(e.payload)) setState(s => { s.roamingFolders = e.payload; });
    }),

    // Skills 增删/同步后斜杠命令要跟着变
    listen("skills:changed", () => {
      void refreshSlashCommands("lyra");
    }),

    // 团队 Skills 同步/增删后刷新 /team:<name> 候选（不影响已开启的会话）
    listen("team-skills:changed", () => {
      void refreshSlashCommands("lyra");
    }),

    // 会话元数据被其他窗口/另一台机器改动：只更新本地，不再回写后端。
    listen<{ threadId: string; mode?: string | null; reasoningEffort?: string | null; unreadTurns?: number; teamSkills?: string[] }>(
      "thread:meta-changed",
      (e) => {
        const { threadId, mode, reasoningEffort, unreadTurns, teamSkills } = e.payload;
        patchThreadSnapshotMeta(threadId, {
          mode: mode === undefined ? undefined : mode ?? "",
          reasoningEffort: reasoningEffort === undefined ? undefined : reasoningEffort ?? "",
          unreadTurns,
          teamSkills,
        });
        // 未读恰恰是给「没打开的那个会话」看的（侧栏红点）：必须先于 currentId 判断落地。
        // 只写本地 state，不再调 api.setThreadUnread，否则与发送方形成回环。
        if (typeof unreadTurns === "number") setState(s => { s.unreadTurns[threadId] = unreadTurns; });
        if (paneThreads[threadId]) {
          setPaneThreads(s => {
            const p = s[threadId];
            if (!p) return;
            if (mode !== undefined) p.mode = mode ?? "";
            if (reasoningEffort !== undefined) p.reasoningEffort = reasoningEffort ?? "";
            if (teamSkills !== undefined) p.teamSkills = teamSkills;
          });
        }
        if (state.currentId !== threadId) return;
        if (mode !== undefined) setState(s => { s.mode = mode ?? ""; });
        if (reasoningEffort !== undefined) setState(s => { s.reasoningEffort = reasoningEffort ?? ""; });
        if (teamSkills !== undefined) setState(s => { s.teamSkills = teamSkills; });
      },
    ),

    // 系统通知点击：跳转到对应会话
    listen<{ threadId: string }>("acp:notify-open", (e) => {
      setView("home");
      void openThread(e.payload.threadId, { viewOnly: true });
    }),

    // 漫游快照重同步（重连/轮次结束自愈）：用 reconcile 按 id 合并，保留未变条目的
    // DOM 与滚动位置、思考/工具展开状态，避免整段重渲染导致的闪烁与跳动。
    listen<{ threadId: string }>("acp:reload", (e) => {
      const id = e.payload.threadId;
      if (state.currentId !== id) {
        if (paneThreads[id]) {
          void api.getThread(id).then((t) => {
            if (!paneThreads[id]) return;
            flushPendingPaneDeltas(id);
            setPaneThreads(s => {
              const p = s[id];
              if (!p) return;
              reconcile(t.items, "id")(p.items);
              p.plan = (t.plan as PlanEntry[] | null) ?? null;
              p.title = t.title;
            });
          });
          return;
        }
        if (threadSnapshots.has(id)) staleThreadSnapshots.add(id);
        return;
      }
      void api.getThread(id).then((t) => {
        if (state.currentId !== id) return;
        flushPendingStreamUpdates();
        setState(s => { reconcile(t.items, "id")(s.items); });
        setState(s => {
          s.plan = (t.plan as PlanEntry[] | null) ?? null;
          s.title = t.title;
        });
      });
    }),

    // 团队/漫游中转站事件
    listen<RelayStatus>("relay:status", (e) => {
      setState(s => { Object.assign(s.relay, e.payload); });
      if (e.payload.connected) {
        void refreshInbox();
        // 重连后强制校准：离线期间对端可能已调整共享模型，旧 peerModels 不能继续复用。
        preloadPeerModels(true);
      }
    }),
    listen<{ peers: Peer[] } | Peer[]>("relay:peers", (e) => {
      setState(s => { s.peers = normalizePeers(e.payload); });
      // 名单变化（有人上线/重连）即强制刷新，避免继续复用该成员断线前的旧模型列表。
      preloadPeerModels(true);
    }),
    // 漫游：对端回传其可选模型/模式，按 token 缓存供选择器使用
    listen<{
      peer: string;
      backends: AgentKind[];
      options: PeerModels["options"];
    }>(
      "relay:peer-models",
      (e) => {
        const { peer, backends, options } = e.payload;
        if (!peer) return;
        setState(s => { s.peerModels[peer] = {
          backends: Array.isArray(backends) ? backends : [],
          options: options ?? {},
        }; });
      },
    ),
    // 漫游：对端回传某目录的本地分支列表，按「token+目录」缓存供 worktree 下拉使用
    listen<{ peer: string; folder: string; current: string; branches: string[] }>(
      "relay:peer-branches",
      (e) => {
        const { peer, folder, current, branches } = e.payload;
        if (!peer) return;
        setState(s => { s.peerBranches[peerBranchKey(peer, folder)] = {
          current: current ?? "",
          branches: Array.isArray(branches) ? branches : [],
        }; });
      },
    ),
    listen<IncomingShare[]>("relay:inbox", (e) => {
      // 漫游召回的快照到达时自动弹出收件箱，用户直接选项目接收
      const known = new Set(state.inbox.map((s) => s.id));
      const hasNewRecall = e.payload.some((s) => s.recall && !known.has(s.id));
      setState(s => { s.inbox = e.payload; });
      if (hasNewRecall) setState(s => { s.inboxPromptAt = Date.now(); });
    }),
    // 本地 worktree 后台创建就绪：切到 worktree 的 cwd 已由后端回写，这里补发暂存的首条提示词
    listen<{ threadId: string }>("acp:worktree-ready", (e) => {
      const id = e.payload.threadId;
      void refreshThreads();
      if (state.currentId === id || paneThreads[id]) {
        void api.getThread(id).then((t) => {
          if (state.currentId === id) setState(s => { s.cwd = t.cwd; });
          if (paneThreads[id]) setPaneThreads(s => { if (s[id]) s[id].cwd = t.cwd; });
        });
      }
      flushWorktreePrompt(id);
    }),
    // 本地 worktree 后台创建失败：丢弃暂存提示词（会话里已有错误系统消息）
    listen<{ threadId: string; error?: string }>("acp:worktree-failed", (e) => {
      pendingWorktreePrompts.delete(e.payload.threadId);
      void refreshThreads();
    }),
    // host 侧：收到漫游请求，入队等本机用户在弹框里确认
    listen<IncomingRoamRequest>("relay:roam-request", (e) => {
      setState(s => { s.incomingRoams = [
        ...s.incomingRoams.filter(r => r.reqId !== e.payload.reqId),
        e.payload,
      ]; });
    }),
    // 日程定时任务运行状态推送：后台自动触发时给非侵入轻提示，不抢当前会话焦点
    (() => {
      const notifiedRuns = new Map<string, ScheduleRunStatus>();
      return onScheduleRunUpdated((run) => {
        if (run.trigger === "manual") return;
        const prev = notifiedRuns.get(run.id);
        if (prev === run.status) return;
        notifiedRuns.set(run.id, run.status);
        if (notifiedRuns.size > 200) {
          const oldest = notifiedRuns.keys().next().value;
          if (oldest !== undefined) notifiedRuns.delete(oldest);
        }
        const label = run.taskName?.trim() || "定时任务";
        const threadAction = run.threadId
          ? {
              label: "查看会话 →",
              onClick: () => {
                setView("home");
                void openThread(run.threadId!);
              },
            }
          : undefined;
        if (run.status === "running") {
          const prefix = run.trigger === "catch_up" ? "定时任务补跑" : "定时任务";
          showToast(`${prefix}「${label}」已启动`, 5500, threadAction);
        } else if (run.status === "failed") {
          const detail = run.error?.trim();
          showToast(
            detail
              ? `定时任务「${label}」执行失败：${detail}`
              : `定时任务「${label}」执行失败`,
            6500,
            threadAction,
          );
        }
      });
    })(),
    // 会话内指挥配置/预设/活动变化：静默同步最新快照
    onDelegateChanged(() => {
      void refreshDelegateSnapshot().catch(() => {});
    }),
    // 被驱动会话状态推送：即时刷新响应式活动条，并在完成或失败时给非侵入可点击轻提示
    (() => {
      const notifiedActivities = new Map<string, DelegationStatus>();
      return onDelegateActivity((activity) => {
        applyDelegateActivityUpdate(activity);
        const prev = notifiedActivities.get(activity.id);
        if (prev === activity.status) return;
        notifiedActivities.set(activity.id, activity.status);
        if (notifiedActivities.size > 200) {
          const oldest = notifiedActivities.keys().next().value;
          if (oldest !== undefined) notifiedActivities.delete(oldest);
        }
        if (activity.threadId && state.currentId === activity.threadId) return;
        const label = activity.targetName?.trim() || activity.targetAlias?.trim() || "协作者";
        const openDrivenAction = activity.threadId
          ? {
              label: "查看会话 →",
              onClick: () => {
                setView("home");
                void refreshThreads().then(() => openThread(activity.threadId));
              },
            }
          : undefined;
        if (activity.status === "completed") {
          const turnsText = activity.turns > 0 ? `（第 ${activity.turns} 轮）` : "";
          showToast(`协作者「${label}」已完成${turnsText}`, 5000, openDrivenAction);
        } else if (activity.status === "failed") {
          const detail = activity.error?.trim();
          showToast(
            detail ? `协作者「${label}」执行失败：${detail}` : `协作者「${label}」执行失败`,
            6500,
            openDrivenAction,
          );
        }
      });
    })(),
  ]);
  // 启动即反映「已暂存好」的更新，让角标立刻出现（新版本的下载交给后端静默处理）
  void api
    .checkUpdate()
    .then((info) => {
      if (info.hasUpdate && info.staged) setState(s => { s.update = { ...info, staged: true }; });
    })
    .catch(() => {
      // 网络不可用等场景静默失败，后端定时器会按周期重试
    });

  // settingsReady 在 initStore 开头已经启动并会尽快 setState；这里 await 只是拿到值供后续
  // 主题迁移、团队刷新、模型预拉等初始化步骤继续使用。
  const settingsResult = await settingsReady;
  if ("error" in settingsResult) throw settingsResult.error;
  const { settings, initialAgent } = settingsResult;

  // 后端可用性兜底拉取：启动检测很快，事件可能在前端监听就绪前已 emit 过；
  // 结果仅用于设置页提示，不参与选择器过滤。
  void api
    .getBackendAvailability()
    .then((a) => {
      if (Object.keys(a).length > 0) setState(s => { reconcile(a)(s.backendAvailability); });
    })
    .catch(() => {
      // 拉取失败按「全部可用」处理，不影响使用
    });
  void refreshAntigravityAccounts();
  void refreshCodexAccounts();

  // 主题以后端 settings.json 为准；后端未设置（老版本/首次升级）时，
  // 把当前 localStorage 里的偏好迁移上去，使其成为可靠真相来源。
  // Starlink 下绝不迁移：A 机首次连接时带着默认 "ink-dark"，会把目标机主题盖掉。
  if (!isThemePref(settings.theme) && !isStarlinkActive()) {
    void persistThemeToBackend(state.theme);
  }

  // 团队/漫游：settings 一就绪就立刻刷新中转状态并读取本地 presence 缓存；
  // 在线名单随后完全由 /v2/events SSE 的 presence 首包和变更推送维护，不再轮询 /v2/peers。
  void refreshRelayStatus();
  void api
    .getRelayPeers()
    .then((peers) => {
      setState(s => { s.peers = normalizePeers(peers); });
      preloadPeerModels();
    })
    .catch(() => {});
  void refreshInbox();
  // 会话内指挥状态预拉：确保打开会话即可看到已启用的指挥条与活跃协作者
  void refreshDelegateSnapshot().catch(() => {});
  void refreshRoamingFolders();

  // 恢复可见分屏的推流与断线期间遗漏的会话内容，不重放用户命令。
  onStarlinkReconnected((sameTarget) => {
    reportActivity(true);
    const visible = visibleThreadIdsForReport() ?? (state.currentId ? [state.currentId] : []);
    for (const id of visible) {
      if (isPendingThreadId(id)) continue;
      if (sameTarget && state.currentId === id) void openThread(id, { viewOnly: true, refreshVisible: true });
      else reloadPaneThread(id);
    }
    void api.getSettings().then(applySettingsFromBackend).catch(() => {});
    const threadsSync = refreshThreads().catch(() => {});
    holdStarlinkResumeSync(threadsSync);
    void refreshProjects().catch(() => {});
    void refreshRoamingFolders().catch(() => {});
    void refreshCodexAccounts().catch(() => {});
    return threadsSync;
  });

  // Web Starlink 切后台再切回前台、且底层 WebSocket 经 starlink_ping 确认存活时，
  // 同样主动拉齐线程运行态与可见会话，避免后台期间漏收状态事件导致队列误发。
  onStarlinkForegroundResumed(() => {
    reportActivity(true);
    const visible = visibleThreadIdsForReport() ?? (state.currentId ? [state.currentId] : []);
    for (const id of visible) {
      if (isPendingThreadId(id)) continue;
      const isTerminal = !!state.threads.find((thread) => thread.id === id)?.terminalThread;
      if (isTerminal) continue;
      if (state.currentId === id) void openThread(id, { viewOnly: true, refreshVisible: true });
      else reloadPaneThread(id);
    }
    const threadsSync = refreshThreads().catch(() => {});
    holdStarlinkResumeSync(threadsSync);
    return threadsSync;
  });

  // 会话/项目列表也是快的本地读取；升级重启后的会话恢复依赖 threads 已就绪，故这里 await 等它俩。
  try {
    await Promise.all([refreshThreads(), refreshProjects()]);
  } finally {
    markStarlinkInitialSyncReady();
  }

  // agent 连接状态与日志：getStatus 可能因 prewarm 抢连接锁而慢，单独异步拉取，绝不能再放进上面
  // 的关键路径阻塞 settings/团队状态/会话列表。
  void api
    .getStatus()
    .then((status) => setState(s => { s.connected = status.connected; s.agent = status.agent; }))
    .catch(() => {});
  void api.getLogs().then((logs) => setState(s => { s.logs = logs; })).catch(() => {});
  // 其他后端在用户切换或打开模型选择器时按需加载。
  void refreshSlashCommands(initialAgent);

  // 漫游模型后台静默「更新」：每 5 分钟强制刷新一轮在线队友的模型列表，
  // 让对端后端配置变化（启用/关闭某后端、换模型）能被及时同步，而无需用户手动重试。
  setInterval(() => preloadPeerModels(true), 5 * 60 * 1000);

  // 升级（手动/静默）重启后优先恢复升级前正在查看的会话；
  // 普通重启时也按浏览器标签页习惯恢复上次打开的激活标签会话（若用户关闭前停留在首页则保持首页）。
  const waitForBotRestore = () =>
    pendingBotRestore
      ? Promise.race([
          pendingBotRestore.catch(() => {}),
          new Promise<void>((resolve) => window.setTimeout(resolve, 2000)),
        ])
      : Promise.resolve();
  void Promise.all([
    (hostWindowTabs() ? Promise.resolve(null) : api.takeRestoreThread())
      .then(async (id) => {
        if (id && !state.currentId && state.threads.some((t) => t.id === id)) {
          await openThread(id).catch(() => {});
          return;
        }
        if (!hostWindowTabs() && !state.currentId) {
          let savedActive = "";
          let savedTabs: string[] = [];
          try {
            savedActive = localStorage.getItem("fd:activeSessionTab") ?? "";
            const rawTabs = JSON.parse(localStorage.getItem("fd:sessionTabs") ?? "[]");
            if (Array.isArray(rawTabs)) savedTabs = rawTabs.filter((x): x is string => typeof x === "string");
          } catch {
            // ignore storage errors
          }
          const candidate =
            (savedActive && state.threads.some((t) => t.id === savedActive) ? savedActive : "") ||
            savedTabs.find((tid) => state.threads.some((t) => t.id === tid)) ||
            "";
          if (candidate && savedActive) {
            await openThread(candidate).catch(() => {});
          }
        }
      })
      .catch(() => {}),
    waitForBotRestore(),
  ]).finally(() => {
    // 目标页面已经稳定后再显示窗口，避免升级重启时先露出新会话页。
    setRestoreSettled(true);
    void api.showMainWindow().catch(() => {});
  });

  // 监听用户交互并节流上报活动，供后端静默升级判断「一段时间没有操作」
  initActivityTracking();
}

const historyPageRequests = new Map<string, Promise<boolean>>();
const historyAnchorTickets = new WeakMap<object, object>();

function ownHistory(id: string, value?: DisplayHistory | null) {
  return value?.owner === id ? value : null;
}
function historyFields(value?: DisplayHistory | null) {
  return { historyBefore: value?.before ?? null, historyAfter: value?.after ?? null, historyRevision: value?.revision };
}
function historyState(id: string) {
  return id === state.currentId ? ownHistory(id,state.history) : ownHistory(id,paneThreads[id]?.history);
}
function currentHistoryItems(id: string) {
  return id === state.currentId ? state.items : paneThreads[id]?.items ?? [];
}
function historyGuard(id: string) {
  const current = state.currentId === id;
  const owner = current ? state : paneThreads[id];
  const generation = current ? openThreadRequest : paneLoadRequests.get(id);
  const valid = () => Boolean(owner) && (current ? state.currentId === id && openThreadRequest === generation
    : state.currentId !== id && paneThreads[id] === owner && paneLoadRequests.get(id) === generation);
  return { current, owner, generation, valid };
}
function writeHistoryWindow(id: string, current: boolean, items: Item[], history: DisplayHistory) {
  flush(() => {
    if (current) setState(s => { s.items = items; s.history = history; });
    else setPaneThreads(s => { if (s[id]) { s[id].items = items; s[id].history = history; } });
  });
  if (current) rememberCurrentThreadSnapshot();
  else savePaneThreadSnapshot(id);
}

export async function returnToThreadHistoryTail(id: string) {
  if (id === state.currentId) await openThread(id,{viewOnly:true,refreshVisible:true,resetHistory:true});
  else if (paneThreads[id]) await hydrateBackgroundPaneThread(id,true,true);
}

export async function loadAdjacentThreadHistory(id: string, direction: "before" | "after" = "before"): Promise<boolean> {
  const cursor = historyState(id)?.[direction];
  if (!cursor) return false;
  const view = historyGuard(id);
  const key = JSON.stringify([id,view.current,view.generation,direction,cursor.revision,cursor.before]);
  const unchanged = () => {
    const edge = historyState(id)?.[direction];
    return view.valid() && edge?.revision === cursor.revision && edge.before === cursor.before;
  };
  const existing = historyPageRequests.get(key);
  if (existing) return existing;
  const pending = (async () => {
    try {
      const page = await api.getThreadHistoryPage(id,cursor,direction === "after" ? direction : undefined);
      if (!unchanged()) return false;
      flushPendingStreamUpdates();
      flushPendingPaneDeltas();
      const next = mergeHistoryPage(snapshot(currentHistoryItems(id)),historyState(id)!,direction,page);
      writeHistoryWindow(id,view.current,next.items,next.history);
      if (direction === "after" && !next.history.after && view.current) {
        await openThread(id,{viewOnly:true,refreshVisible:true});
      }
      return true;
    } catch (error) {
      if (!unchanged()) return false;
      if (!/历史已更新/.test(String(error))) throw error;
      await returnToThreadHistoryTail(id);
      return false;
    }
  })().finally(() => historyPageRequests.delete(key));
  historyPageRequests.set(key,pending);
  return pending;
}

/** Search/timeline uses one bounded original-item-ID lookup; legacy full views already contain the item. */
export async function revealOlderThreadItem(id: string,itemId: number,active = () => true) {
  const view = historyGuard(id);
  const owner = view.owner;
  if (!owner || !active()) return false;
  const ticket = {};
  historyAnchorTickets.set(owner,ticket);
  const valid = () => active() && view.valid() && historyAnchorTickets.get(owner) === ticket;
  if (!currentHistoryItems(id).some(item => item.id === itemId)) {
    const currentHistory = historyState(id);
    if (!currentHistory || (!currentHistory.before && !currentHistory.after)) return false;
    const page = await api.getThreadHistoryAt(id,itemId);
    if (!valid() || !page || page.items.length > 96 || !page.items.some(item => item.id === itemId)) return false;
    const history = displayHistory({...page,id});
    if (!history || history.revision !== historyState(id)?.revision) return false;
    flushPendingStreamUpdates();
    flushPendingPaneDeltas();
    writeHistoryWindow(id,view.current,page.items,history);
  }
  if (!valid()) return false;
  await ensureHistoryItems([itemId],id);
  return valid() && currentHistoryItems(id).some(item => item.id === itemId);
}
