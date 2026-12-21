import { resolveHandoff, type NativeHandoff } from "./handoff";
import { forbidsDelegation } from "./quickTurn";
import { hostStore, type Summary } from "./hostStore";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { createSignal } from "solid-js";
import { newBrowserUuid as uuid } from "../browserUuid";
import { changeBot, checkRevision, earlier, memoryPage, snapshot, stale, type Action, type Change, type LiveStatus, type View } from "./exchange";
import { ask, detail, drafts, entries, pauseViewer, refresh, refreshDirectory, readyToWrite, remoteLive, remoteSession, visibleRemote, waiting } from "./viewer";
import { expire, ingestExtractedMemories, prepareBook, type ExtractedMemoryCandidate } from "./memory";
import { api } from "../ipc";
import { isStarlinkActive } from "../starlink/bridge";
import { isTauriRuntime } from "../starlink/env";
import { ensureModelOptions, modelChoices, showToast, state, setState, sendPromptTo, respondPermission, createTerminalThread } from "../store";
import { resolveSimpleModeTarget } from "../simpleMode";
import { menuRevision, startNewSession, terminalMenu, type SessionProfile } from "../newSession";
import {
  extractReadOnlyClues, inferWorkCwd, inferWorkExecutor, isReadOnlyToolItem,
  type ExecutorInferenceContext,
} from "./executorInference";
import { enqueuePrompt, failedQueueIds, queuedPrompts, releasePromptQueue } from "../promptQueue";
import { enqueueTerminalPrompt, terminalQueueFailedIds, terminalQueuedPrompts } from "../terminalPromptQueue";
import { getTerminalGroup } from "../terminalSessions";
import type { PromptImage, PermissionRequest, TerminalMenuMode } from "../types";
import { projectTerminal } from "./terminalStatus";
import { buildRouting, referencedId, routePacket, sessionNameInInput, sessionTitleMatches, type RouteChoice, type RoutingContext } from "./routing";
import {
  active, appendInput, applyReport, extractActionPayload, resolveBotDecision, finish, hasWorkTarget, line, newBot, publicText,
  sensitive, stripLiveActionFence, workInput, workUpdate, retireLegacyCoordination, taskMatter,
  type Bot, type BotBrainConfig, type BotSettings, type ChatLine, type Decision, type ReplyTarget, type Task, type WorkStatus,
} from "./conversation";

export const localBots = () => isTauriRuntime() && !isStarlinkActive();
export const [localDirectoryReady, setLocalDirectoryReady] = createSignal(false);
export const [bots, setBots] = createSignal<Bot[]>([]);
export const [openBotIds, setOpenBotIds] = createSignal<string[]>([]);
export const [creatingPane, setCreatingPane] = createSignal(false);
export const [botId, setBotId] = createSignal("");
export const [collapsed, setCollapsed] = createSignal(false);
export const [brainLive, setBrainLive] = createSignal<Record<string, LiveStatus>>({});
export function getBotLive(id: string): LiveStatus | undefined {
  return localBots() ? brainLive()[id] : (detail()?.id === id ? remoteLive() : undefined);
}
function sameLive(a?: LiveStatus, b?: LiveStatus) {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.phase === b.phase
    && a.preview === b.preview
    && (a.tools?.length ?? 0) === (b.tools?.length ?? 0)
    && (a.tools ?? []).every((t, i) => t === b.tools?.[i]);
}
function setBotBrainLive(id: string, live?: LiveStatus) {
  setBrainLive(prev => {
    if (!live || (!live.phase && !live.preview && !live.tools?.length)) {
      if (!(id in prev)) return prev;
      const next = { ...prev };
      delete next[id];
      return next;
    }
    if (sameLive(prev[id], live)) return prev;
    return { ...prev, [id]: live };
  });
}
const stopRequested = new Map<string, {stopped:boolean;generation:number}>();
const CURRENT_BRAIN_VERSION = 3;
let brainBackgroundMs = 12_000;
let brainSlowToolMs = 6_000;
let brainStreamGraceMs = 22_000;
export function setBrainBackgroundBudget(opts: { foregroundMs?: number; slowToolMs?: number; streamGraceMs?: number }) {
  if (opts.foregroundMs !== undefined) brainBackgroundMs = opts.foregroundMs;
  if (opts.slowToolMs !== undefined) brainSlowToolMs = opts.slowToolMs;
  if (opts.streamGraceMs !== undefined) brainStreamGraceMs = opts.streamGraceMs;
}
type BrainBackground = {
  background: {
    threadId: string;
    afterItemId: number;
    promptText: string;
    model: string;
    reasoningEffort: string | null;
    startedAt: number;
    clues?: string;
    terminal?: TerminalMenuMode;
    menuId?: string;
    sessionName?: string;
  };
};
type BrainReply = string | NativeHandoff | { quickAnswer: string } | BrainBackground;
const activeTurnCancels = new Map<string, () => Promise<void>>();
export const panel = () => openBotIds().length > 0 || creatingPane();
export function setPanel(open: boolean) {
  if (!open) {
    trimHistory();
    setOpenBotIds([]);
    setCreatingPane(false);
    setCollapsed(false);
    return;
  }
  setCollapsed(false);
  if (openBotIds().length > 0 || creatingPane()) return;
  const first = botId() || directory()[0]?.id || "";
  if (first) {
    if(localBots()) void storage.read(first).catch(notifyError);
    setBotId(first);
    setOpenBotIds([first]);
  } else {
    setCreatingPane(true);
  }
}
export const available = () => localBots() || visibleRemote();
const [hostIndex, setHostIndex] = createSignal<Summary[]>([]);
const browsingHistory = new Set<string>();
function trimHistory(id?: string) {
  if (id) browsingHistory.delete(id); else browsingHistory.clear();
  setBots(rows => rows.map(b => (!id || b.id === id) && b.lines.length > 32 ? {...b, lines:b.lines.slice(-32)} : b));
}
const [counts,setCounts] = createSignal<Record<string,number>>({});
export const directory = () => localBots() ? hostIndex() : entries();
export const localUnread = (id:string) => Math.max(0,(counts()[id] ?? 0) - (bots().find(b=>b.id===id)?.lines.length ?? 0));
export const getBotView = (id: string): View | undefined => localBots()
  ? bots().find(b => b.id === id)
  : visibleRemote() && detail()?.id === id ? detail() : undefined;
export const notifyError = (e: unknown) => showToast(String(e));

let hostGeneration = 0;
const storage = hostStore(async <T,>(op:Record<string,unknown>) => {
  const generation=hostGeneration;
  if(!localBots()) throw Error(stale);
  const result=await invoke<T>("personal_bot_store",{op});
  if(!localBots() || generation!==hostGeneration) throw Error(stale);
  return result;
}, ({bot,total})=>{
  if (!localBots()) return;
  const old=bots().find(b=>b.id===bot.id);
  if (old && old.revision>bot.revision) return;
  prepareBook(bot);
  // Keep already opened pages at their existing positions across new tails.
  const oldStart=(counts()[bot.id] ?? 0) - (old?.lines.length ?? 0);
  const offset=total-bot.lines.length-oldStart;
  const view = browsingHistory.has(bot.id) && old && offset>0 && offset<=old.lines.length
    ? {...bot,lines:[...old.lines.slice(0,offset),...bot.lines]}
    : bot.lines.length > 32 ? {...bot,lines:bot.lines.slice(-32)} : bot;
  setCounts(prev=>({...prev,[bot.id]:total}));
  setBots(prev=>prev.some(b=>b.id===bot.id)?prev.map(b=>b.id===bot.id?view:b):[...prev,view]);
  const summary={id:bot.id,name:bot.name,wake:!!bot.pending || bot.tasks.some(t=>active(t)||t.phase==="waiting")};
  setHostIndex(prev=>prev.some(b=>b.id===bot.id)?prev.map(b=>b.id===bot.id?summary:b):[...prev,summary]);
}, id=>{
  setHostIndex(prev=>prev.filter(b=>b.id!==id)); setBots(prev=>prev.filter(b=>b.id!==id));
  setCounts(prev=>{const next={...prev}; delete next[id]; return next;});
});
function edit(id:string,change:(b:Bot)=>void|false,create?:Bot,remove=false) {
  return storage.edit(id,b=>{prepareBook(b); return change(b)},create,remove);
}
export const storedUserLine = async (id:string,key:string) => (await storage.line(id,key))?.role==="user";
export async function loadLocalHistory(id:string) {
  const b=bots().find(b=>b.id===id), before=localUnread(id);
  if (!b || !before) return;
  const rows=await storage.page(id,b.revision,before);
  if(bots().find(row=>row.id===id)?.revision!==b.revision || localUnread(id)!==before) return;
  browsingHistory.add(id);
  setBots(prev=>prev.map(current=>current.id===id ? {...current,lines:[...rows,...current.lines]} : current));
}
function visibleIndex() { return hostIndex().map(({id,name})=>({id,name})); }

export function select(id: string) {
  const resolved = id || directory()[0]?.id || "";
  const switching = panel() && resolved !== botId();
  setBotId(resolved);
  setCollapsed(false);
  if (!resolved) {
    if (!localBots()) setOpenBotIds([]);
    setCreatingPane(true);
    return;
  }
  setCreatingPane(false);
  if (localBots()) {
    void storage.read(resolved).catch(notifyError);
    setOpenBotIds(prev => (prev.includes(resolved) ? prev : [...prev, resolved]));
  } else {
    setOpenBotIds([resolved]);
    if (switching && remoteSession()) void sync(resolved);
  }
}

export function toggleBotPane(id: string) {
  if (!id) {
    select("");
    return;
  }
  if (openBotIds().includes(id) && !collapsed()) {
    closeBotPane(id);
  } else {
    select(id);
  }
}

export function closeBotPane(id: string) {
  trimHistory(id);
  setOpenBotIds(prev => {
    const next = prev.filter(item => item !== id);
    if (botId() === id) setBotId(next.at(-1) ?? directory()[0]?.id ?? "");
    return next;
  });
}

export function openCreateBotPane() {
  setCreatingPane(true);
  setCollapsed(false);
}

const requestPattern = /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/i;

function botName(value: string) {
  if (typeof value !== "string" || !value.trim() || value.length > 30) throw Error("请填写 Bot 名称（最多 30 个字符）");
  return value.trim();
}

// A phone and the desktop can submit the same new name at the same time
// with different UUIDs. Reject this brief overlap only. Long-lived replay
// protection is the per-request key in the desktop transaction above.
const creating = new Map<string, string>();
async function createLocal(value: string, request: string) {
  if (typeof request !== "string" || !requestPattern.test(request)) throw Error("创建请求已失效，请重新打开创建表单");
  const name = botName(value);
  const pending = creating.get(name);
  if (pending && pending !== request) throw Error("同名 Bot 刚刚在另一窗口创建，请核对 Bot 列表。");
  const bot = newBot({ name, remember: true }, request);
  creating.set(name, request);
  const clear = () => { if (creating.get(name) === request) creating.delete(name); };
  try {
    await edit(request, () => {}, bot);
    window.setTimeout(clear, 2000);
    return request;
  } catch (e) {
    clear();
    throw e;
  }
}

type Changes = Pick<BotSettings, "name" | "remember" | "profile" | "brain">;

function validateBrainConfig(brain?: BotBrainConfig): BotBrainConfig | undefined {
  if (!brain) return undefined;
  if (brain.mode === "lightweight") return { mode: "lightweight" };
  if (brain.mode === "lyra") {
    const model = brain.profile?.model?.trim();
    if (!model) throw Error("请选择 Bot 对话使用的模型");
    return {
      mode: "lyra",
      profile: {
        cwd: brain.profile?.cwd ?? "",
        freshScratch: brain.profile?.freshScratch ?? true,
        roam: null,
        quote: "",
        agentKind: "lyra",
        model,
        mode: brain.profile?.mode ?? state.settings?.defaultMode ?? "build",
        reasoningEffort: brain.profile?.reasoningEffort?.trim() || "",
      },
    };
  }
  if (brain.mode === "cli") {
    const preset = terminalMenu(brain.profile?.terminalMenuId);
    if (!preset) throw Error("请选择有效的 CLI 终端预设作为 Bot 大脑");
    if (!preset.mode || preset.mode === "command") {
      throw Error("Bot 对话大脑仅支持 AI CLI 终端（如 Codex / Claude Code / Antigravity），不支持普通命令终端");
    }
    return {
      mode: "cli",
      profile: {
        cwd: brain.profile?.cwd?.trim() ?? "",
        freshScratch: !brain.profile?.cwd?.trim(),
        roam: null,
        terminalMenuId: preset.id,
        quote: "",
        agentKind: "lyra",
        model: preset.model || "",
        mode: state.settings?.defaultMode ?? "build",
        reasoningEffort: "",
      },
      allowDirectWrite: !!brain.allowDirectWrite,
    };
  }
  throw Error("不支持的 Bot 大脑模式");
}

function brainChanged(prev?: BotBrainConfig, next?: BotBrainConfig) {
  const a = prev ?? { mode: "lightweight" as const };
  const b = next ?? { mode: "lightweight" as const };
  return a.mode !== b.mode
    || a.profile?.model !== b.profile?.model
    || a.profile?.reasoningEffort !== b.profile?.reasoningEffort
    || a.profile?.terminalMenuId !== b.profile?.terminalMenuId
    || a.profile?.cwd !== b.profile?.cwd;
}

async function saveLocal(settings: Changes, id: string, revision: number) {
  const { name, profile, remember } = settings;
  const brain = "brain" in settings ? validateBrainConfig(settings.brain) : undefined;
  if (typeof remember !== "boolean" || (profile && !hasWorkTarget({profile}))) throw Error("请核对 Bot 配置");
  if (!await edit(id, b => {
    checkRevision(b, revision);
    b.name = botName(name);
    b.remember = remember;
    // Omitted means untouched, including older worker/cwd and CLI bindings.
    if (profile) {
      b.profile = profile;
      delete b.worker;
      delete b.cwd;
    }
    if ("brain" in settings) {
      if (b.brainThreadId && brainChanged(b.brain, brain)) {
        b.retiredBrainThreadIds = [...(b.retiredBrainThreadIds ?? []), b.brainThreadId].slice(-12);
        delete b.brainThreadId;
      }
      if (!brain || brain.mode === "lightweight") delete b.brain;
      else b.brain = brain;
    }
  })) throw Error(stale);
}

async function removeLocal(id: string, revision?: number) {
  if (!await edit(id, bot => {
    if (revision !== undefined) checkRevision(bot, revision);
    if (bot.pending || bot.tasks.some(active)) throw Error("请先停止进行中的工作");
  }, undefined, true)) throw Error(stale);
  localStorage.removeItem("nova.bot.draft." + id);
  localStorage.removeItem("nova.bot.request." + id);
  recent.delete(id);
  for (const [name, request] of creating) if (request === id) creating.delete(name);
  closeBotPane(id);
  if (botId() === id) setBotId(directory()[0]?.id ?? "");
}

export function sessionProfile(bot: BotSettings): SessionProfile {
  return bot.profile ?? {
    cwd: bot.cwd ?? "", freshScratch: !bot.cwd, roam: null, terminalMenuId: undefined,
    quote: "", agentKind: bot.worker?.agentKind ?? "lyra", model: bot.worker?.model ?? "",
    mode: state.settings?.defaultMode ?? "build", reasoningEffort: bot.worker?.reasoningEffort ?? "",
  };
}

export function continuableSessions() {
  return state.threads.filter(t => !t.subagent && !t.experienceThread && !t.employeeThread && !t.botBrain);
}

function userReference(bot: Bot, reply?: ReplyTarget, historical?: ChatLine|null): ReplyTarget | undefined {
  if (!reply) return;
  if (typeof reply.id !== "string") throw Error(stale);
  if (reply.kind === "session") {
    const target = continuableSessions().find(t => t.id === reply.id);
    if (!target || target.personalWork && !bot.tasks.some(task => task.id === target.id && task.linked)) {
      throw Error("原会话不可用，未派发。请选择本 Bot 可以继续的 Nova 会话。");
    }
    return {kind: "session", id: target.id, title: publicText(target.title).slice(0, 100)};
  }
  if (reply.kind === "task") {
    const task = bot.tasks.find(t => t.id === reply.id);
    if (!task) throw Error(stale);
    return {kind: "task", id: task.id, title: publicText(task.title).slice(0, 100), phase: task.phase};
  }
  const line = reply.kind === "message" && (bot.lines.find(l => l.id === reply.id) ?? (historical?.id===reply.id ? historical : null));
  if (!line) throw Error(stale);
  return {kind: "message", id: line.id, role: line.role, snippet: line.role === "user" ? publicText(line.text).slice(0, 120) : "已引用消息", task: line.task ?? line.topicTask};
}

function buildInferenceContext(bot: Bot, input: string, decisionCwd?: string): ExecutorInferenceContext {
  const lyraOpt = state.modelOptions.lyra?.configOptions?.find(o => o.id === "model");
  const defaultLyraModel = lyraOpt?.currentValue || lyraOpt?.options?.[0]?.value || undefined;
  const lightweightModel = state.settings?.sceneModels?.lightweight?.find(
    m => m.agentKind === "lyra" && m.model?.trim(),
  )?.model?.trim();
  const simpleMode = !!state.settings?.simpleMode;
  const simpleTarget = simpleMode ? resolveSimpleModeTarget(state.modelOptions.lyra?.serverSceneModels) : undefined;
  const recentUserLines = bot.lines
    .filter(l => l.role === "user" && !l.preference && l.text.trim() !== input.trim())
    .slice(-4)
    .map(l => l.text);
  return {
    input,
    decisionCwd,
    recentUserLines,
    memory: bot.memory,
    sessions: continuableSessions(),
    projects: (state.projects ?? []).map(p => p.path?.trim()).filter((p): p is string => !!p),
    terminalMenuItems: state.settings?.terminalMenuItems ?? [],
    availableModels: modelChoices("lyra", state.modelOptions.lyra).map(m => ({ value: m.value, name: m.name })),
    defaultLyraModel,
    lightweightModel,
    simpleMode,
    simpleTarget,
    botBrain: bot.brain,
    legacyProfile: bot.profile,
    legacyWorker: bot.worker,
    legacyCwd: bot.cwd,
  };
}

function inferWorkCwdForBot(bot: Bot, input: string, decisionCwd?: string): string {
  return inferWorkCwd(buildInferenceContext(bot, input, decisionCwd));
}

function startProfile(bot: Bot, override?: SessionProfile, input = "", decisionCwd?: string): SessionProfile | undefined {
  if (override) return hasWorkTarget({ profile: override }) ? override : undefined;
  const ctx = buildInferenceContext(bot, input, decisionCwd);
  const inferredCwd = inferWorkCwd(ctx);
  const inferred = inferWorkExecutor(ctx, inferredCwd);
  if (!inferred) return undefined;
  return {
    cwd: inferredCwd,
    freshScratch: !inferredCwd,
    roam: null,
    quote: "",
    agentKind: inferred.agentKind,
    model: inferred.model,
    mode: state.settings?.defaultMode ?? "build",
    reasoningEffort: inferred.reasoningEffort ?? "",
    terminalMenuId: inferred.terminalMenuId,
    ...(inferred.simple !== undefined ? { simple: inferred.simple } : {}),
  };
}

async function resolveStartProfile(
  bot: Bot,
  override: SessionProfile | undefined,
  input: string,
  decisionCwd: string | undefined,
  assertActive: () => void,
): Promise<SessionProfile | undefined> {
  if (!override && !state.modelOptions.lyra?.configOptions?.length) {
    await ensureModelOptions("lyra").catch(() => {});
    assertActive();
  }
  const resolved = startProfile(bot, override, input, decisionCwd);
  if (!resolved) return undefined;
  if (resolved.terminalMenuId && !resolved.menuRevision) {
    const rev = await menuRevision(resolved.terminalMenuId);
    assertActive();
    return { ...resolved, menuRevision: rev };
  }
  return resolved;
}

async function status(botId: string, threadId: string, after: number, expectedOverride?: string) {
  if (!localBots()) throw Error("Bot 仅可在本机使用");
  const bot = bots().find(b => b.id === botId);
  const task = bot?.tasks.find(t => t.id === threadId);
  const input = bot?.lines.find(l => l.id === task?.request && l.role === "user")?.text;
  const expected = expectedOverride ?? task?.dispatchedText ?? (input ? workInput(input) : undefined);
  const found = await invoke<WorkStatus | null>("bot_work_status", { botId, threadId, after, expected });
  if (!found || !task || !localBots()) return found;
  if (queuedPrompts().some(p => p.id === task.request) || terminalQueuedPrompts().some(p => p.id === task.request)) {
    found.running = true;
    found.attention = failedQueueIds().has(task.request) || terminalQueueFailedIds().has(task.request) ? "队列发送失败" : "已排队";
    found.report = null;
    return found;
  }
  if (!found.terminal || found.terminal === "command") return found;
  // Read the same public transcript and PTY lifecycle as TerminalSessionView.
  // No screen scraping, agent-specific commands, or terminal output as input.
  const [turns, live] = await Promise.all([api.getAgyTerminalTurns(threadId), api.getTerminalCliState(threadId)]);
  const tab = getTerminalGroup("thread:" + threadId).tabs()[0];
  return projectTerminal(found, turns, live, tab?.status(), task, expected);
}

const busy = new Set<string>();
const recent = new Map<string, { input: string; at: number }>();
async function dispatchSingleTask(
  id: string,
  request: string,
  input: string,
  model: string,
  decision: Extract<Decision, { action: "start" | "continue" }>,
  override?: SessionProfile,
  images: PromptImage[] = [],
  replyTo?: ReplyTarget,
) {
  const snapshot = bots().find(b => b.id === id);
  if (!snapshot) return false;
  const checkStopped = () => {
    const turn = stopRequested.get(id);
    if(turn?.stopped) throw Error("对话已停止");
    if(!localBots() || turn && turn.generation !== hostGeneration) throw Error(stale);
  };
  checkStopped();
  const existingBotTask = decision.action === "continue"
    ? snapshot.tasks.find(t => t.id === decision.threadId)
    : undefined;
  const adoptingThread = decision.action === "continue" && !existingBotTask && replyTo?.kind === "session" && replyTo.id === decision.threadId
    ? continuableSessions().find(t => t.id === decision.threadId)
    : undefined;
  let before = existingBotTask
    ? await status(id, existingBotTask.id, existingBotTask.after)
    : adoptingThread
      ? await invoke<WorkStatus>("bot_inspect_session", { threadId: adoptingThread.id }).catch(() => null)
      : null;
  if (adoptingThread && before?.terminal && before.terminal !== "command") {
    const [turns, live] = await Promise.all([api.getAgyTerminalTurns(adoptingThread.id), api.getTerminalCliState(adoptingThread.id)]);
    const tab = getTerminalGroup("thread:" + adoptingThread.id).tabs()[0];
    before = projectTerminal(before, turns, live, tab?.status(), { after: turns.length, phase: "starting" });
  }
  const continuing = !!(existingBotTask || adoptingThread);
  const resolvedProfile = decision.action === "start"
    ? await resolveStartProfile(snapshot, override, input, decision.cwd, checkStopped)
    : undefined;
  const preset = decision.action === "start" && resolvedProfile ? terminalMenu(resolvedProfile.terminalMenuId) : undefined;
  const workText = workInput(input, decision.brief, decision.acceptance);
  const cleanInput = input.trim();
  const useDisplayText = !preset && (!continuing || !(before?.running || adoptingThread?.running));

  const saved = await edit(id, bot => {
    checkStopped();
    if (bot.pending !== request) return false;
    delete bot.pending;
    const respond = (answer: string, configureWork = false) => {
      line(bot, "assistant", answer);
      const last = bot.lines[bot.lines.length - 1];
      last.chatModel = model;
      if (configureWork) last.configureWork = true;
      bot.context.push({ role: "assistant", content: answer });
    };
    let task: Task;
    if (decision.action === "continue") {
      if (existingBotTask) {
        const original = bot.tasks.find(t => t.id === existingBotTask.id);
        if (!original || !before) return respond("原工作会话不可用，未重复派发。请确认是否另开工作。");
        if (original.phase === "cancelling" || original.phase === "starting") return respond("工作正在切换状态，请稍后补充。");
        if (override && (override.terminalMenuId !== original.menuId ||
          (!original.terminal && (override.model !== before.target.model || override.agentKind !== before.target.agentKind)))) {
          return respond("继续工作沿用原会话配置。如需更改，请在右侧工作会话操作。");
        }
        if (before.terminal === "command" || before.attention || original.attention) {
          return respond("请在原工作会话处理终端输入、排队或审批。");
        }
        if (before.report && (active(original) || original.phase === "waiting")) applyReport(bot, original, before.report);
        if (original.approval || state.permissions.some(p => p.threadId === original.id)) {
          return respond("请在原工作会话处理审批，Bot 不会代为确认。");
        }
        task = original;
        task.after = before.cursor;
        task.target = { ...before.target, reasoningEffort: before.reasoningEffort };
        delete task.confirmed;
      } else if (adoptingThread && before) {
        if (override) return respond("已有会话沿用原配置。请先重置「本次新建会话」，再向这条会话补充。");
        if (before.terminal === "command") return respond("这是命令终端。请打开原工作会话，由你确认并发送输入。");
        if (before.attention) return respond("请先在原工作会话处理终端输入或审批。");
        if (state.permissions.some(p => p.threadId === adoptingThread.id)) {
          return respond("该会话正等待审批，请先在工作会话处理审批。");
        }
        const menuName = adoptingThread.terminalConfig?.menuItemId
          ? state.settings?.terminalMenuItems?.find(m => m.id === adoptingThread.terminalConfig?.menuItemId)?.name
          : undefined;
        task = {
          id: adoptingThread.id,
          title: decision.title || adoptingThread.title || "续聊会话",
          target: { ...before.target, reasoningEffort: before.reasoningEffort },
          terminal: adoptingThread.terminalConfig?.mode,
          menuId: adoptingThread.terminalConfig?.menuItemId,
          sessionName: menuName,
          phase: "starting",
          request,
          linked: true,
          adopted: true,
          started: Date.now(),
          after: before.cursor,
        };
        bot.tasks.push(task);
      } else {
        return respond("找不到对应的已有会话，请确认会话是否存在或让我为你新建工作会话。");
      }
    } else {
      if (!resolvedProfile || !hasWorkTarget({ profile: resolvedProfile })) {
        return respond(
          "还没有可用的工作模型或 AI CLI。请先在 Nova 设置中配置模型或 AI CLI 预设，或在工作区开过一次会话后再试；原请求保留在聊天里。",
          true,
        );
      }
      task = {
        id: request,
        title: decision.title,
        target: {
          agentKind: resolvedProfile.agentKind,
          model: preset ? preset.model || "" : resolvedProfile.model,
          reasoningEffort: preset ? undefined : resolvedProfile.reasoningEffort || undefined,
        },
        terminal: preset ? preset.mode ?? "command" : undefined,
        menuId: preset?.id,
        sessionName: preset?.name,
        phase: "starting",
        request,
        linked: false,
        started: Date.now(),
        after: 0,
      };
      const relatedId = replyTo?.kind === "message" ? replyTo.task : replyTo?.id;
      const related = relatedId && bot.tasks.find(t => t.id === relatedId);
      task.matter = related ? taskMatter(related) : { id: task.id, title: task.title };
      bot.tasks.push(task);
    }
    bot.selected = task.id;
    const entry = bot.lines.find(item => item.id === request && item.role === "user");
    if (entry) entry.topicTask = task.id;
    if (decision.reply) {
      line(bot, "assistant", decision.reply);
      bot.lines[bot.lines.length - 1].chatModel = model;
    }
    task.request = request;
    task.dispatchedText = useDisplayText ? cleanInput : workText;
    task.phase = "starting";
    task.started = Date.now();
    bot.context.push({
      role: "assistant",
      content: JSON.stringify({ action: decision.action, title: task.title }),
    });
  });

  const task = saved?.tasks.find(t => t.request === request);
  if (!task) return true;
  if (!localBots()) throw Error("请返回本机");

  try {
    checkStopped();
    if (continuing) {
      const adopt = !!adoptingThread;
      const claimed = await invoke<boolean>(
        "claim_bot_input",
        adopt
          ? { botId: id, threadId: task.id, requestId: request, adopt: true }
          : { botId: id, threadId: task.id, requestId: request },
      );
      if (!claimed) return true;
      checkStopped();
      if (!localBots()) throw Error("请返回本机");
      if (task.terminal) {
        enqueueTerminalPrompt(task.id, workText, images, request);
      } else if (before?.running || adoptingThread?.running) {
        enqueuePrompt(task.id, workText, images, request);
      } else {
        await sendPromptTo(task.id, workText, images, { displayText: cleanInput }).finally(() => releasePromptQueue(task.id));
      }
    } else {
      const threadId = await startNewSession(
        resolvedProfile!,
        { text: workText, images, ...(useDisplayText ? { displayText: cleanInput } : {}) },
        { botId: id, requestId: request },
        checkStopped,
      );
      if (threadId !== task.id) throw Error("会话登记未确认，请查看工作区");
    }

    const receipt = localBots() ? await status(id, task.id, task.after).catch(() => null) : null;
    await edit(id, bot => {
      const work = bot.tasks.find(t => t.request === request);
      if (!work || work.phase !== "starting") return false;
      work.linked = true;
      const source = images.length && bot.lines.find(l => l.role === "user" && l.id === request);
      if (source) source.filesForwarded = true;
      work.confirmed = receipt?.confirmed;
      work.attention = receipt?.attention;
      if (work.terminal === "command") {
        workUpdate(bot, work, "dispatch", `已创建「${work.title}」。${manualNotice}`);
        work.phase = "waiting";
      } else {
        if (!decision.reply) {
          workUpdate(bot, work, "dispatch", continuing
            ? `好，我继续跟进「${work.title}」。`
            : `好，我来帮你处理「${work.title}」，弄好了发你。`);
        }
        if (receipt?.report) applyReport(bot, work, receipt.report);
        else if (receipt?.running) work.phase = "running";
      }
    });
    if (snapshot.remember) {
      void maybeExtractMemories(id, request, input, decision.reply || `已安排任务：${task.title}`);
    }
    return true;
  } catch (error) {
    const rawMsg = error instanceof Error ? error.message : String(error);
    const message = publicText(rawMsg).slice(0, 180);
    const work = bots().find(b => b.id === id)?.tasks.find(t => t.request === request);
    const observed = work && localBots() ? await status(id, work.id, work.after).catch(() => undefined) : undefined;
    await edit(id, bot => {
      const t = bot.tasks.find(x => x.request === request);
      if (!t || t.phase !== "starting") return false;
      if (observed) { t.linked = true; t.confirmed = observed.confirmed; }
      if (observed?.report) applyReport(bot, t, observed.report);
      else if (observed?.running) t.phase = "running";
      else finish(bot, t, observed === undefined ? "interrupted" : "failed", message + "\n未验证，未自动重试。");
    });
    return true;
  }
}

const CLI_PHASE_LABELS: Record<string, string> = {
  working: "思考中…",
  tool_use: "思考中…",
  reviewing: "正在回复…",
  error: "思考中…",
};

type TurnBriefing = {
  memory?: { key: string; value: string; kind?: string; scope?: string }[];
  corrections?: { key: string; scope?: string; value: string | null }[];
  recentReceipts?: { title: string; phase: string; result: string; verification: string }[];
  reference?: { kind: string; role?: string; snippet?: string; title?: string };
};

function parseTurnBriefing(bot: Bot): TurnBriefing | undefined {
  const tail = bot.context.at(-1);
  if (tail?.role !== "user") return undefined;
  try {
    const obj = JSON.parse(tail.content) as Record<string, unknown>;
    return {
      memory: Array.isArray(obj.memory) ? obj.memory as TurnBriefing["memory"] : undefined,
      corrections: Array.isArray(obj.corrections) ? obj.corrections as TurnBriefing["corrections"] : undefined,
      recentReceipts: Array.isArray(obj.recentReceipts) ? obj.recentReceipts as TurnBriefing["recentReceipts"] : undefined,
      reference: obj.reference && typeof obj.reference === "object" ? obj.reference as TurnBriefing["reference"] : undefined,
    };
  } catch {
    return undefined;
  }
}

function knownProjectPaths(bot: Bot): string[] {
  const paths = [
    bot.profile?.cwd?.trim(),
    bot.brain?.profile?.cwd?.trim(),
    ...(state.projects ?? []).map(p => p.path?.trim()),
    ...continuableSessions()
      .slice()
      .sort((a, b) => (b.updatedAt ?? 0) - (a.updatedAt ?? 0))
      .slice(0, 6)
      .map(t => t.cwd?.trim()),
  ].filter((p): p is string => !!p);
  return [...new Set(paths)].slice(0, 8);
}

function buildBrainPrompt(
  bot: Bot,
  input: string,
  isSeed: boolean,
  engine: "lyra" | "cli",
  briefing?: TurnBriefing,
  extraPacket?: Record<string, unknown>,
  currentRequestId?: string,
) {
  const parts: string[] = [];
  if (isSeed) {
    parts.push(
      `你是「${bot.name}」，用户长期默契的私人 AI 伙伴（运行在 Nova ${engine === "cli" ? "AI CLI" : "原生 Lyra"} 会话引擎上）。`,
      "说话风格像一个真正懂你的长期伙伴：自然、敏锐、直接、有温度，先说结论再给要点；不要用“派单/工单/追加工作会话/验收标准”这类生硬的客服或流程术语，也不要明知故问地机械反问。",
      "理解上下文的铁律：结合刚才的对话、已记住的偏好和最近处理过的事项，直接领会用户的简短追问（例如“再查下”“继续”“lyra”“不是告诉你了吗”），顺着话题继续帮用户解决，而不是推回去让用户重复。",
      "分工原则（聊天永远流畅、不阻塞）：",
      "- **自己直接完成**：闲聊、讨论、解释、建议，以及查目录/读文件/查 git/查代码实现等快速查询，直接调用原生只读工具查清楚并用自然中文回答；不要把简单的聊天或追问推给工作会话。",
      ...(engine === "lyra" ? ["- **需要独立动手时调用 delegate_work**：仅当确实要做实质工程改动（写代码、修 Bug、重构、多文件修改、跑构建/测试）或明确要续接前面已打开的工作会话时，再单独调用 `delegate_work`（独立目标 `start`，承接前面已有工作 `continue`）。调用 `continue` 时原会话已有完整上下文，通常无需填 `context`；调用 `start` 时 `context`/`acceptance` 只放前文原文约束，不要自己改写或编造。不要同时调用其他工具，也不要输出 nova-action 代码块。"] : [
      "- **调度独立工作会话（任务）**：凡是涉及写代码、修 Bug、功能开发、重构、多文件改动、清理代码、跑构建/测试套件、提交/合并/发布，以及需要续接已有工作会话的补充/纠偏，**不要在当前聊天大脑里硬扛**——先用一两句自然的话说明你会怎么处理，然后在回复末尾附带一个代码块交给独立执行器：",
      "```nova-action",
      '{"action":"start","title":"简短标题","cwd":"本事项由用户明确指定的目录（可选）","context":["本事项前文中必要的文件名、所需改动、约束原文"],"acceptance":["用户要求的验收原文"],"reply":"自然简短说明（可选）"}',
      "```",
      ]),
      "- 真正缺少关键决策、无法从上下文推断时，再用自然口吻提具体问题（必要时用 ask 表单让用户一键选择），避免空泛反问。",
      "- 除上述情况外，直接自然回复，不要输出 JSON 或 nova-action 代码块。",
    );
    if (bot.memory.length) {
      const mem = bot.memory.slice(-16).map(m => `- [${m.kind}${m.scope ? "/" + m.scope : ""}] ${m.key}: ${m.value}`).join("\n");
      parts.push("【已记住的长期偏好与事实】\n" + mem);
    }
    const projects = knownProjectPaths(bot);
    if (projects.length) {
      parts.push("【本机常用项目目录】\n" + projects.map(p => `- ${p}`).join("\n"));
    }
    // Carry compact recent conversation context across brain thread rotations (e.g. after background promotion).
    const priorLines = bot.lines
      .filter(l => l.id !== currentRequestId && !l.preference && !l.privateContext && !sensitive(l.text))
      .slice(-8);
    if (priorLines.length) {
      let budget = 2600;
      const excerpts: string[] = [];
      for (const l of priorLines) {
        const clean = publicText(l.text).trim().slice(0, 380);
        if (!clean) continue;
        const entry = `${l.role === "user" ? "用户" : bot.name}：${clean}`;
        if (entry.length > budget) break;
        budget -= entry.length + 1;
        excerpts.push(entry);
      }
      if (excerpts.length) {
        parts.push("【近期对话上下文】\n" + excerpts.join("\n"));
      }
    }
  }
  const activeBackground = bot.tasks.filter(active).slice(-6).map(t => ({
    id: t.id,
    title: publicText(t.title).slice(0, 60),
    phase: t.phase,
    background: !!t.background,
  }));
  if (activeBackground.length) {
    parts.push("【当前后台运行中的任务】\n" + JSON.stringify(activeBackground));
  }
  if (briefing?.corrections?.length) {
    const corr = briefing.corrections
      .map(c => `- ${c.scope ? `[${c.scope}] ` : ""}${c.key}: ${c.value === null ? "已忘记（不要再使用旧值）" : `已更新为「${c.value}」`}`)
      .join("\n");
    parts.push("【记忆最新变更（严格以此为准）】\n" + corr);
  }
  if (!isSeed && briefing?.memory?.length) {
    const mem = briefing.memory.map(m => `- [${m.kind ?? "fact"}${m.scope ? "/" + m.scope : ""}] ${m.key}: ${m.value}`).join("\n");
    parts.push("【本轮相关长期记忆】\n" + mem);
  }
  if (briefing?.recentReceipts?.length) {
    const recs = briefing.recentReceipts.map(r => `- 「${r.title}」(${r.phase})：${r.result}${r.verification ? `；验证：${r.verification}` : ""}`).join("\n");
    parts.push("【最近任务执行回执】\n" + recs);
  }
  const noteList = bot.matterNotes ? Object.values(bot.matterNotes).sort((a, b) => b.updatedAt - a.updatedAt).slice(0, 6) : [];
  if (noteList.length) {
    const notes = noteList.map(n => `- ${n.title}: ${n.summary}${n.nextStep ? `（下一步：${n.nextStep}）` : ""}`).join("\n");
    parts.push("【当前事项工作笔记】\n" + notes);
  }
  const recentSessions = continuableSessions()
    .slice()
    .sort((a, b) => (b.updatedAt ?? 0) - (a.updatedAt ?? 0))
    .slice(0, 6)
    .map(t => ({ id: t.id, title: publicText(t.title).slice(0, 80), cwd: t.cwd, running: !!t.running }));
  if (recentSessions.length) {
    parts.push("【近期普通 Nova 会话】\n" + JSON.stringify(recentSessions));
  }
  if (briefing?.reference) {
    parts.push("【用户本轮引用】\n" + JSON.stringify(briefing.reference));
  }
  if (extraPacket && Object.keys(extraPacket).length) {
    parts.push("【上下文线索】\n" + JSON.stringify(extraPacket));
  }
  parts.push("【用户消息】\n" + input);
  return parts.join("\n\n");
}

async function waitCliBrainReply(
  botId: string,
  threadId: string,
  beforeTurns: number,
  meta: { promptText: string; model: string; terminal?: TerminalMenuMode; menuId?: string; sessionName?: string },
): Promise<BrainReply> {
  const startedAt = Date.now();
  let sawRunning = false;
  let lastText = "";
  let lastTextAt = startedAt;
  let stableCount = 0;
  let cancelled = false;
  activeTurnCancels.set(botId, async () => {
    cancelled = true;
    await api.cancelTurn(threadId).catch(() => {});
  });
  try {
    while (localBots() && !cancelled) {
      const [turns, live] = await Promise.all([
        api.getAgyTerminalTurns(threadId).catch(() => []),
        api.getTerminalCliState(threadId).catch(() => null),
      ]);
      if (cancelled) break;
      const now = Date.now();
      const tab = getTerminalGroup("thread:" + threadId).tabs()[0];
      const livePhase = live?.phase ?? "";
      const phase = (livePhase && CLI_PHASE_LABELS[livePhase]) || "思考中…";

      const running = !!live && (livePhase === "working" || livePhase === "tool_use" || livePhase === "reviewing");
      if (running) sawRunning = true;

      const latest = turns.length > beforeTurns ? turns[turns.length - 1] : undefined;
      const text = (latest?.response ?? "").trim();
      const preview = text && livePhase !== "tool_use" ? stripLiveActionFence(text).slice(-4000) : undefined;
      setBotBrainLive(botId, { phase, preview });
      if (text) {
        if (text !== lastText) {
          lastText = text;
          lastTextAt = now;
          stableCount = 0;
        } else if (!running) {
          stableCount += 1;
          if (stableCount >= 2 || livePhase === "idle") return text;
        }
      } else if (sawRunning && livePhase === "error") {
        throw Error("CLI 大脑执行失败，可打开底层会话查看详情。");
      } else if (tab?.status() === "exited" && !text) {
        throw Error("CLI 大脑会话已退出，请重新发送或切换大脑配置。");
      }
      const elapsed = now - startedAt;
      const activelyStreaming = !!text && (now - lastTextAt) < 2_500 && livePhase !== "tool_use";
      if (elapsed >= brainBackgroundMs && (!activelyStreaming || elapsed >= brainStreamGraceMs)) {
        return {
          background: {
            threadId,
            afterItemId: beforeTurns,
            promptText: meta.promptText,
            model: meta.model,
            reasoningEffort: null,
            startedAt,
            terminal: meta.terminal,
            menuId: meta.menuId,
            sessionName: meta.sessionName,
          },
        };
      }
      await new Promise(r => window.setTimeout(r, 400));
    }
    if (cancelled) throw Error("对话已停止");
    throw Error(stale);
  } finally {
    activeTurnCancels.delete(botId);
    setBotBrainLive(botId, undefined);
  }
}

async function waitLyraBrainReply(
  botId: string,
  threadId: string,
  afterItemId: number,
  meta: { promptText: string; model: string; reasoningEffort: string | null },
): Promise<BrainReply> {
  const startedAt = Date.now();
  let lastPreviewLen = 0;
  let lastPreviewAt = startedAt;
  const toolFirstSeen = new Map<string, number>();
  let cancelled = false;
  activeTurnCancels.set(botId, async () => {
    cancelled = true;
    await api.cancelTurn(threadId).catch(() => {});
  });
  try {
    setBotBrainLive(botId, { phase: "思考中…" });
    while (localBots() && !cancelled) {
      const pendingPerm = state.permissions.find(p => p.threadId === threadId);
      let phase = pendingPerm
        ? `等待你确认：${pendingPerm.toolCall?.title || "执行操作"}…`
        : "思考中…";
      const thread = await api.getThread(threadId).catch(() => null);
      if (cancelled) break;
      const now = Date.now();
      if (thread) {
        const fresh = thread.items.filter(item => item.id > afterItemId);
        const toolItems = fresh.filter((item): item is Extract<typeof item, { type: "tool" }> => item.type === "tool");
        const runningTools = toolItems.filter(t => !/^(completed|failed|error|cancelled)$/i.test(t.status || ""));
        const liveRaw = fresh
          .filter((item): item is Extract<typeof item, { type: "assistant" }> => item.type === "assistant")
          .map(item => item.text.trim())
          .filter(Boolean)
          .join("\n\n");
        if (liveRaw.length > lastPreviewLen) {
          lastPreviewLen = liveRaw.length;
          lastPreviewAt = now;
        }
        const latest = fresh[fresh.length - 1];
        const streamingFinalText = !pendingPerm && runningTools.length === 0 && latest?.type === "assistant" && liveRaw.length > 0;
        const preview = streamingFinalText ? stripLiveActionFence(liveRaw).slice(-4000) : undefined;
        if (!pendingPerm) {
          phase = streamingFinalText ? "正在回复…" : "思考中…";
        }
        // Keep Bot chat clean: never expose raw tool names/chips or sync-to-async internals.
        setBotBrainLive(botId, { phase, preview });

        const turnIndex = fresh.findIndex(item => item.type === "turn");
        if (turnIndex >= 0) {
          const turn = fresh[turnIndex];
          const slice = fresh.slice(0, turnIndex);
          const errItem = [...slice].reverse().find(item => item.type === "system" && item.level === "error");
          if (turn.type === "turn" && /^(cancelled|force_cancelled|aborted)$/.test(turn.stopReason ?? "")) {
            throw Error("对话已停止");
          }
          if (turn.type === "turn" && (turn.stopReason === "needs_confirmation" || pendingPerm)) {
            throw Error("这轮仍需在原会话确认，未派发工作");
          }
          if (turn.type === "turn" && turn.stopReason === "bot_handoff") {
            // Only the host-validated, isolated native call can carry a packet.
            const call = slice.find(item => item.type === "tool" && item.kind === "bot_dispatch" && item.status === "completed");
            const p = call?.type === "tool" ? call.rawInput : undefined;
            return { handoff:true, packet:p && typeof p === "object" && !Array.isArray(p) ? p as Record<string,unknown> : undefined };
          }
          if (turn.type === "turn" && turn.stopReason === "error") {
            if (errItem && errItem.type === "system") throw Error(errItem.text);
            throw Error("Bot 执行出错，请稍后重试");
          }
          const answer = slice
            .filter((item): item is Extract<typeof item, { type: "assistant" }> => item.type === "assistant")
            .map(item => item.text.trim())
            .filter(Boolean)
            .join("\n\n");
          if (answer) return turn.type === "turn" && turn.stopReason === "bot_quick_answer" ? { quickAnswer: answer } : answer;
          if (errItem && errItem.type === "system") throw Error(errItem.text);
          throw Error("Bot 未返回可用的回答");
        }

        // Only cancel and hand off when real read-only tools have actually been invoked (`toolItems.length > 0`).
        // Pure thinking / pure chat turns (0 tools) must NEVER be hijacked into a background work session.
        const safeReadOnly = toolItems.length > 0 && toolItems.every(isReadOnlyToolItem);
        let longestRunningToolMs = 0;
        for (const t of runningTools) {
          const key = t.toolCallId || String(t.id);
          const first = toolFirstSeen.get(key) ?? now;
          if (!toolFirstSeen.has(key)) toolFirstSeen.set(key, first);
          longestRunningToolMs = Math.max(longestRunningToolMs, now - first);
        }
        const elapsed = now - startedAt;
        const activelyStreaming = streamingFinalText && (now - lastPreviewAt) < 2_500;
        const slowTool = runningTools.length > 0 && longestRunningToolMs >= brainSlowToolMs;
        const multiStep = toolItems.length >= 3 && elapsed >= brainSlowToolMs && !activelyStreaming;
        const overBudget = elapsed >= brainBackgroundMs && (!activelyStreaming || elapsed >= brainStreamGraceMs);
        if (safeReadOnly && (slowTool || multiStep || overBudget)) {
          return {
            background: {
              threadId,
              afterItemId,
              promptText: meta.promptText,
              model: meta.model,
              reasoningEffort: meta.reasoningEffort,
              startedAt,
              clues: extractReadOnlyClues(toolItems),
            },
          };
        }
      } else if (now - startedAt >= brainBackgroundMs) {
        return {
          background: {
            threadId,
            afterItemId,
            promptText: meta.promptText,
            model: meta.model,
            reasoningEffort: meta.reasoningEffort,
            startedAt,
          },
        };
      }
      await new Promise(r => window.setTimeout(r, 200));
    }
    if (cancelled) throw Error("对话已停止");
    throw Error(stale);
  } finally {
    activeTurnCancels.delete(botId);
    setBotBrainLive(botId, undefined);
  }
}

async function runBotBrain(
  bot: Bot,
  request: string,
  input: string,
  images: PromptImage[],
  briefing?: TurnBriefing,
  extraPacket?: Record<string, unknown>,
): Promise<{ raw: BrainReply; modelLabel: string }> {
  const brain = bot.brain;

  if (brain?.mode === "cli") {
    const preset = terminalMenu(brain.profile?.terminalMenuId);
    if (!preset || !preset.mode || preset.mode === "command") {
      throw Error("Bot 配置的 CLI 终端预设不可用，请在管理中重新选择大脑。");
    }
    setBotBrainLive(bot.id, { phase: `正在唤醒 ${preset.name}…` });
    let threadId = bot.brainThreadId;
    let beforeTurns = 0;
    if (threadId) {
      const [existing, cliLive] = await Promise.all([
        api.getAgyTerminalTurns(threadId).catch(() => null),
        api.getTerminalCliState(threadId).catch(() => null),
      ]);
      const cliBusy = !!cliLive && (cliLive.phase === "working" || cliLive.phase === "tool_use" || cliLive.phase === "reviewing");
      if (!existing || cliBusy) threadId = undefined;
      else beforeTurns = existing.length;
    }
    let promptText = "";
    if (!threadId) {
      const cwd = brain.profile?.cwd?.trim() || inferWorkCwdForBot(bot, input) || bot.profile?.cwd?.trim() || bot.cwd?.trim() || await api.scratchDir();
      promptText = buildBrainPrompt(bot, input, true, "cli", briefing, extraPacket, request);
      threadId = await createTerminalThread(cwd, preset, { text: promptText, images }, null, null, undefined);
      await invoke("bot_mark_brain_thread", { threadId }).catch(() => {});
      await edit(bot.id, b => {
        if (b.brainThreadId && b.brainThreadId !== threadId) {
          b.retiredBrainThreadIds = [...(b.retiredBrainThreadIds ?? []), b.brainThreadId].slice(-12);
        }
        b.brainThreadId = threadId;
        b.brainVersion = CURRENT_BRAIN_VERSION;
      }).catch(() => {});
    } else {
      promptText = buildBrainPrompt(bot, input, false, "cli", briefing, extraPacket, request);
      enqueueTerminalPrompt(threadId, promptText, images, request);
    }
    if (stopRequested.get(bot.id)?.stopped) { await api.cancelTurn(threadId).catch(() => {}); throw Error("对话已停止"); }
    const raw = await waitCliBrainReply(bot.id, threadId, beforeTurns, {
      promptText,
      model: preset.model || "",
      terminal: preset.mode,
      menuId: preset.id,
      sessionName: preset.name,
    });
    return { raw, modelLabel: `CLI · ${preset.name}` };
  }

  // Native Lyra session engine for both custom Lyra and default lightweight brains
  let model = "";
  let reasoningEffort: string | null = null;
  let modelLabel = "";
  if (brain?.mode === "lyra" && brain.profile?.model?.trim()) {
    model = brain.profile.model.trim();
    reasoningEffort = model.includes("/variant/") ? null : (brain.profile.reasoningEffort?.trim() || null);
    modelLabel = reasoningEffort ? `${model} · ${reasoningEffort}` : model;
  } else {
    model = await invoke<string>("personal_bot_lightweight").catch(e => { throw Error(String(e)); });
    if (!model || !localBots()) throw Error("请检查目标机「设置 → 场景模型 → 轻量化」");
    modelLabel = model;
  }

  let threadId = bot.brainVersion === CURRENT_BRAIN_VERSION ? bot.brainThreadId : undefined;
  let afterItemId = 0;
  let isSeed = false;
  if (threadId) {
    const existing = await api.getThread(threadId).catch(() => null);
    const meta = state.threads.find(t => t.id === threadId);
    const idle = !meta?.running && !meta?.personalWork && (!existing?.items.length || existing.items.at(-1)?.type === "turn");
    if (
      existing
      && existing.agentKind === "lyra"
      && !existing.terminalThread
      && idle
      && (existing.model || "") === model
      && (existing.reasoningEffort || null) === reasoningEffort
    ) {
      afterItemId = existing.items.at(-1)?.id ?? 0;
      isSeed = existing.items.length === 0;
    } else {
      threadId = undefined;
    }
  }
  if (!threadId) {
    const cwd = brain?.profile?.cwd?.trim()
      || inferWorkCwdForBot(bot, input)
      || bot.profile?.cwd?.trim()
      || bot.cwd?.trim()
      || await api.scratchDir();
    const created = await api.createThread(
      cwd,
      "lyra",
      model,
      "build",
      reasoningEffort,
      false,
      false,
      null,
      null,
      null,
      undefined,
      true,
    );
    threadId = created.id;
    isSeed = true;
    await edit(bot.id, b => {
      if (b.brainThreadId && b.brainThreadId !== threadId) {
        b.retiredBrainThreadIds = [...(b.retiredBrainThreadIds ?? []), b.brainThreadId].slice(-12);
      }
      b.brainThreadId = threadId;
      b.brainVersion = CURRENT_BRAIN_VERSION;
    }).catch(() => {});
  }
  const promptText = buildBrainPrompt(bot, input, isSeed, "lyra", briefing, extraPacket, request);
  await api.sendPrompt(threadId, promptText, images);
  if (stopRequested.get(bot.id)?.stopped) { await api.cancelTurn(threadId).catch(() => {}); throw Error("对话已停止"); }
  const raw = await waitLyraBrainReply(bot.id, threadId, afterItemId, { promptText, model, reasoningEffort });
  return { raw, modelLabel };
}

async function handoffBrainToBackground(
  id: string,
  request: string,
  input: string,
  bg: BrainBackground["background"],
  override: SessionProfile | undefined,
  images: PromptImage[],
  replyTo?: ReplyTarget,
) {
  const snapshot = bots().find(b => b.id === id);
  if (!snapshot) return false;
  const checkStopped = () => {
    const turn = stopRequested.get(id);
    if (turn?.stopped) throw Error("对话已停止");
    if (!localBots() || (turn && turn.generation !== hostGeneration)) throw Error(stale);
  };
  const cleanInput = input.trim();
  const titleSeed = publicText(cleanInput).replace(/\s+/g, " ").trim().slice(0, 48) || "后台处理";

  // 1. Stop and cleanly roll back ONLY the aborted read-only turn on the persistent brain
  //    (no forking of the Bot's brain thread or brain model).
  await api.cancelTurn(bg.threadId).catch(() => {});
  if (!bg.terminal) {
    await invoke("bot_rollback_brain_turn", {
      threadId: bg.threadId,
      afterItemId: bg.afterItemId,
      userInput: cleanInput,
      promptText: bg.promptText,
    }).catch(() => {});
  }
  checkStopped();

  // 2. Infer the right work executor (model or AI CLI) & cwd from context, user habits, and history.
  const resolvedProfile = await resolveStartProfile(snapshot, override, cleanInput, undefined, checkStopped);
  if (!resolvedProfile || !hasWorkTarget({ profile: resolvedProfile })) {
    await edit(id, bot => {
      if (bot.pending !== request) return false;
      delete bot.pending;
      line(bot, "assistant", "当前没有可用的后台执行器，请先在 Nova 设置中配置模型或 AI CLI 预设后重试。");
    });
    return true;
  }
  const preset = resolvedProfile.terminalMenuId ? terminalMenu(resolvedProfile.terminalMenuId) : undefined;
  const isTerminal = !!preset;

  // 3. Register task and launch a clean independent background session showing raw user input only.
  const saved = await edit(id, bot => {
    checkStopped();
    if (bot.pending !== request) return false;
    delete bot.pending;
    // Keep bot.brainThreadId intact: it was rolled back cleanly (or reset if CLI had to abort).
    if (bg.terminal && bot.brainThreadId === bg.threadId) {
      bot.retiredBrainThreadIds = [...(bot.retiredBrainThreadIds ?? []), bg.threadId].slice(-12);
      delete bot.brainThreadId;
    }
    const existing = bot.tasks.find(t => t.id === request);
    const task: Task = existing ?? {
      id: request,
      title: titleSeed,
      phase: "starting",
      target: {
        agentKind: resolvedProfile.agentKind,
        model: preset ? preset.model || "" : resolvedProfile.model,
        reasoningEffort: preset ? undefined : resolvedProfile.reasoningEffort || undefined,
      },
      terminal: preset ? preset.mode ?? "command" : undefined,
      menuId: preset?.id,
      sessionName: preset?.name,
      request,
      after: 0,
      started: bg.startedAt,
      linked: false,
      background: true,
      dispatchedText: cleanInput,
    };
    task.title = titleSeed;
    task.request = request;
    task.after = 0;
    task.started = bg.startedAt;
    task.background = true;
    task.dispatchedText = cleanInput;
    if (!task.matter) {
      const relatedId = replyTo?.kind === "message" ? replyTo.task : replyTo?.id;
      const related = relatedId && bot.tasks.find(t => t.id === relatedId);
      task.matter = related ? taskMatter(related) : { id: task.id, title: task.title };
    }
    if (!existing) bot.tasks.push(task);
    bot.selected = task.id;
    const entry = bot.lines.find(item => item.id === request && item.role === "user");
    if (entry) {
      entry.topicTask = task.id;
      if (images.length) entry.filesForwarded = true;
    }
  });
  const task = saved?.tasks.find(t => t.request === request);
  if (!task || !localBots()) return true;

  const recentContextLines = snapshot.lines
    .filter(l => l.id !== request && !l.preference && !l.privateContext && !l.workUpdate && !sensitive(l.text))
    .slice(-4)
    .map(l => `${l.role === "user" ? "用户" : snapshot.name}：${publicText(l.text).trim().slice(0, 220)}`)
    .filter(Boolean);
  const recentContextBlock = recentContextLines.length
    ? "[近期对话背景（仅供理解用户意图，回答时请直接聚焦用户最新请求）]\n" + recentContextLines.join("\n")
    : "";
  const hiddenContext = !isTerminal
    ? [recentContextBlock, bg.clues || ""].filter(Boolean).join("\n\n") || undefined
    : undefined;

  const threadId = await startNewSession(
    resolvedProfile,
    {
      text: cleanInput,
      images,
      displayText: cleanInput,
      hiddenContext,
    },
    { botId: id, requestId: request },
    checkStopped,
    { background: !isTerminal },
  );
  if (threadId !== task.id) throw Error("后台工作会话登记未确认，请查看工作区");

  const receipt = localBots() ? await status(id, task.id, task.after, cleanInput).catch(() => null) : null;
  await edit(id, bot => {
    const work = bot.tasks.find(t => t.request === request);
    if (!work || work.phase !== "starting") return false;
    work.linked = true;
    work.confirmed = receipt?.confirmed;
    work.attention = receipt?.attention;
    if (receipt?.report) {
      applyReport(bot, work, receipt.report);
    } else {
      // Transition silently without posting a sync-to-async notice bubble.
      work.phase = "running";
    }
  });
  if (receipt?.report?.answer && snapshot.remember) {
    void maybeExtractMemories(id, request, cleanInput, receipt.report.answer);
  }
  return true;
}

async function stopLocalTurn(id: string) {
  if (!localBots()) return false;
  const active = stopRequested.get(id);
  if (active) active.stopped = true;
  const cancel = activeTurnCancels.get(id);
  if (cancel) {
    await cancel();
    return true;
  }
  if (active) return true;
  const b = bots().find(row => row.id === id);
  if (b?.brainThreadId) {
    await api.cancelTurn(b.brainThreadId).catch(() => {});
  }
  if (b?.pending && !busy.has(id)) {
    await edit(id, bot => {
      if (!bot.pending) return false;
      delete bot.pending;
      line(bot, "assistant", "已停止本轮回复。");
    }).catch(() => {});
  }
  setBotBrainLive(id, undefined);
  return true;
}

export async function stopBotTurn(id: string) {
  if (localBots()) return stopLocalTurn(id);
  await remote<boolean>({ kind: "stop_turn", id });
}

const TRIVIAL_MEMORY_INPUT = /^(?:你好|您好|嗨|哈喽|早|早安|晚安|好的?|行|可以|收到|明白|了解|知道了|谢谢|多谢|感谢|嗯+|哦+|ok|okay|yes|no|thanks|hi|hello)[！!。.~ ]*$/i;

async function maybeExtractMemories(botId: string, sourceLineId: string, userText: string, assistantText: string) {
  try {
    const cleanUser = userText.trim();
    if (!localBots() || cleanUser.length < 4 || TRIVIAL_MEMORY_INPUT.test(cleanUser)) return;
    const bot = bots().find(b => b.id === botId);
    if (!bot?.remember) return;
    const brainModel = bot.brain?.mode === "lyra" ? bot.brain.profile?.model?.trim() : "";
    const lightModel = await invoke<string>("personal_bot_lightweight").catch(() => "");
    const fallbackModel = lightModel ? undefined : (brainModel || undefined);
    if (!lightModel && !fallbackModel) return;
    const transcript = `用户：${cleanUser.slice(0, 800)}\nBot：${assistantText.slice(0, 600)}`;
    const raw = await invoke<string>("personal_bot_summarize", {
      systemPrompt: [
        "你是个人助手的长期记忆提炼器。只提取**用户明确表达或确认**、在未来对话仍长期有用的信息：如用户称呼、语言/回复风格、常用执行器/模型/CLI 习惯（如 Codex/Antigravity/某模型）、常用项目目录/分支/技术栈、个人背景事实、重要长期决策或承诺。",
        "不要提取一次性任务指令、临时提问、报错日志、密钥/口令、或授权免审批指令。",
        '严格仅输出纯 JSON，不要加任何解释或反引号：{"memories":[{"kind":"preference"|"fact"|"decision"|"commitment","scope":"","key":"不超过16字主题","value":"简洁事实值，不含反引号和换行"}]}。',
        'scope 规则：通用/全局习惯与事实必须填 ""（空字符串，不要填 global）；仅明确属于某个具体项目时才填项目名（如 "nova-client"）。',
        '若无值得长期记住的新信息，返回 {"memories":[]}。',
      ].join("\n"),
      input: transcript,
      ...(fallbackModel ? { model: fallbackModel } : {}),
    }).catch(err => {
      console.warn("Bot 自动记忆提炼请求失败", err);
      return "";
    });
    if (!raw) return;
    const cleaned = raw.replace(/^```(?:json)?\s*|\s*```$/gim, "").trim();
    const match = cleaned.match(/\{[\s\S]*\}/);
    if (!match) return;
    const parsed = JSON.parse(match[0]) as { memories?: ExtractedMemoryCandidate[] };
    if (!Array.isArray(parsed.memories) || !parsed.memories.length) return;
    await edit(botId, b => {
      if (!b.remember) return false;
      const added = ingestExtractedMemories(b, parsed.memories!, sourceLineId);
      if (!added) return false;
    }).catch(err => console.warn("Bot 自动记忆入库失败", err));
  } catch (err) {
    console.warn("Bot 自动记忆解析跳过", err);
  }
}

async function sendLocal(
  id: string,
  text: string,
  override?: SessionProfile,
  requestId = uuid(),
  images: PromptImage[] = [],
  revision?: number,
  accepted?: (value: boolean) => void,
  replyTo?: ReplyTarget,
) {
  const input = text.trim();
  if (!input || busy.has(id) || !localBots()) return false;
  if (sensitive(input) || publicText(input) !== input) throw Error("请移除密钥或私有推理后再发送");
  const key = JSON.stringify([input, replyTo?.kind, replyTo?.id]);
  const last = recent.get(id);
  if (last?.input === key && Date.now() - last.at < 2000) {
    // A newly confirmed profile can immediately complete the blocked request.
    // The durable request ID, revision and per-Bot lock still reject replays.
    const bot = bots().find(b => b.id === id);
    if (!bot?.lines.at(-1)?.configureWork || !(override || hasWorkTarget(bot))) return false;
  }
  busy.add(id);
  const turn = {stopped:false, generation:hostGeneration};
  stopRequested.set(id,turn);
  const checkTurn = () => { if(turn.stopped) throw Error("对话已停止"); if(!localBots() || turn.generation !== hostGeneration) throw Error(stale); };
  let request = "";
  let durable = false;
  const initial: { route?: RoutingContext } = {};
  try {
    if(await storage.line(id,requestId)) return false;
    const historical = replyTo?.kind==="message" ? await storage.line(id,replyTo.id) : null;
    const snapshot = await edit(id, bot => {
      if (bot.lines.some(l => l.id === requestId)) return false;
      if (revision !== undefined) checkRevision(bot, revision);
      if (bot.pending) return false;
      const reference = userReference(bot, replyTo, historical);
      const title = !reference && sessionNameInInput(input);
      const named: RouteChoice[] = title ? continuableSessions()
        .filter(t => !t.personalWork && sessionTitleMatches(t.title, title))
        .map(t => ({ kind: "session", id: t.id, title: publicText(t.title).slice(0, 100) })) : [];
      const route = initial.route = buildRouting(bot, input, named);
      request = appendInput(bot, input, requestId, { replyTo: reference, focus: route.target, attachmentCount: images.length });
    });
    if (!snapshot) return false;
    // The request ID is durable now. A lost viewer ACK never restarts the model.
    durable = true;
    accepted?.(true);
    recent.set(id, { input: key, at: Date.now() });
    if (snapshot.pending !== request) return true;
    if (!localBots()) throw Error("请返回本机");

    const route = initial.route!;
    const userLine = snapshot.lines.find(l => l.id === request);
    const reference = userLine?.replyTo;
    let extraPacket: Record<string, unknown> | undefined;
    if (!referencedId(reference) && (route.named || route.matches.length || route.follows || route.shortAnswer)) {
      extraPacket = { candidateSessions: routePacket(route) };
    }
    const sendToWork = (handoff: NativeHandoff = {handoff:true}): Decision => {
      if (forbidsDelegation(input)) return {action:"chat",title:"",reply:"按你的要求，我没有另开或追加工作会话。"};
      return resolveHandoff(handoff, snapshot, request, input, reference, route, images.length > 0);
    };
    let model = "";
    let decision: Decision;
    let sawAttachments = false;
    let quickAnswer = false;
    const routeTarget = reference && (reference.kind === "task" || reference.kind === "session") ? reference : undefined;
    const beforeCurrent = snapshot.lines.slice(0, -1);
    const prevUserIdx = beforeCurrent.findLastIndex(l => l.role === "user");
    const confirmingRouteChoice = !!(
      routeTarget
      && !forbidsDelegation(input)
      && beforeCurrent
        .slice(prevUserIdx + 1)
        .some(l => l.role === "assistant" && l.routeChoices?.candidates.some(c => c.id === routeTarget.id))
    );
    if (userLine?.preference) {
      decision = { action: "chat", reply: "已更新私人记忆。", title: "" };
    } else if (confirmingRouteChoice && routeTarget) {
      // User directly clicked one of the offered disambiguation route options -> execute immediately without re-asking.
      decision = {
        action: "continue",
        title: routeTarget.title,
        threadId: routeTarget.id,
        resolved: routeTarget,
      };
    } else {
      checkTurn();
      const briefing = parseTurnBriefing(snapshot);
      const brainResult = await runBotBrain(snapshot, request, input, images, briefing, extraPacket);
      model = brainResult.modelLabel;
      sawAttachments = typeof brainResult.raw === "string" || "quickAnswer" in brainResult.raw || "background" in brainResult.raw;
      checkTurn();
      if (typeof brainResult.raw === "object" && "background" in brainResult.raw) {
        return await handoffBrainToBackground(id, request, input, brainResult.raw.background, override, images, reference);
      } else if (typeof brainResult.raw === "object" && "handoff" in brainResult.raw) {
        decision = sendToWork(brainResult.raw);
      } else if (typeof brainResult.raw === "object") {
        // A verified quick-tool answer is content, not a dispatch packet, even if
        // the file contained JSON/action fences. Do not extract memory from it.
        quickAnswer = true;
        decision = { action:"chat", title:"", reply:publicText(brainResult.raw.quickAnswer) };
      } else {
        const { parsed, prose } = extractActionPayload(brainResult.raw);
        if (parsed?.action === "start" || parsed?.action === "continue") {
          // CLI brains use a fenced decision rather than a native tool. Apply
          // the same grounding/permission rules, including to older brief fields.
          const legacyQuotes = (value: unknown) => typeof value === "string" ? (value.trim() ? [value.trim()] : []) : value;
          decision = sendToWork({handoff:true, packet:{...parsed, context:parsed.context ?? legacyQuotes(parsed.brief), acceptance:legacyQuotes(parsed.acceptance)}});
        } else {
          decision = resolveBotDecision(parsed, prose, input, undefined, reference, route);
        }
      }
    }

    if (decision.action !== "chat" && forbidsDelegation(input)) {
      decision = {action:"chat",title:"",reply:"按你的要求，我没有另开或追加工作会话。"};
    }
    if (decision.action === "chat") {
      const reply = decision;
      await edit(id, bot => {
        if (bot.pending !== request) return false;
        delete bot.pending;
        line(bot, "assistant", decision.reply);
        const lastLine = bot.lines[bot.lines.length - 1];
        lastLine.chatModel = model;
        if (decision.form) lastLine.askForm = decision.form;
        if (decision.choices?.length) lastLine.routeChoices = { request, candidates: decision.choices, hasAttachments: images.length > 0 };
        const entry = bot.lines.find(item => item.id === request && item.role === "user");
        if (entry && images.length && sawAttachments && !reply.choices) entry.filesForwarded = true;
        // Topic references only ground later supplements for this Bot's work.
        if (entry && !decision.choices && !entry.preference) {
          const topic = referencedId(reference) ?? (route.matches.length === 1 ? route.matches[0].id : undefined);
          if (topic && bot.tasks.some(task => task.id === topic && task.linked)) entry.topicTask = topic;
        }
        if (quickAnswer && entry) entry.privateContext = true;
        bot.context.push({ role: "assistant", content: quickAnswer ? "已反馈目标机快查结果。" : decision.reply });
      });
      if (!quickAnswer && !userLine?.preference && snapshot.remember) {
        void maybeExtractMemories(id, request, input, decision.reply);
      }
      return true;
    }

    const dispatchReference = decision.action === "continue" && decision.resolved?.kind === "session"
      ? userReference(snapshot, decision.resolved) : reference;
    return await dispatchSingleTask(id, request, input, model, decision, override, images, dispatchReference);
  } catch (error) {
    if (!durable) throw error;
    const rawMsg = error instanceof Error ? error.message : String(error);
    const stopped = rawMsg === "对话已停止";
    const message = publicText(rawMsg).slice(0, 180);
    const work = bots().find(b => b.id === id)?.tasks.find(t => t.request === request);
    const observed = work && localBots() ? await status(id, work.id, work.after).catch(() => undefined) : undefined;
    await edit(id, bot => {
      const task = bot.tasks.find(t => t.request === request);
      if (task) {
        if (observed) { task.linked = true; task.confirmed = observed.confirmed; }
        if (observed?.report) applyReport(bot, task, observed.report);
        else if (observed?.running) task.phase = "running";
        else finish(bot, task, observed === undefined ? "interrupted" : "failed", message + "\n未验证，未自动重试。");
      } else if (bot.pending === request) {
        delete bot.pending;
        line(bot, "assistant", stopped ? "已停止本轮回复。" : message.replace(/[。！!]+$/, "") + "。未派发工作。");
      }
    });
    return true;
  } finally { stopRequested.delete(id); busy.delete(id); }
}

// Called only after the native one-shot claim, never from event contents.
async function serve(a: Action) {
  if (!localBots()) throw Error(stale);
  if (a.kind === "index") return visibleIndex();
  if (a.kind === "read") {
    const index=visibleIndex(), id=(index.find(row=>row.id===a.id) ?? index[0])?.id;
    if (!id) return {index,waiting:[],live:null};
    const owner=bots().find(b=>b.id===id) ?? await storage.read(id);
    if(!owner) throw Error(stale);
    const result=snapshot([owner],id,a.id===id?a.revision:undefined);
    const waiting=state.permissions.filter(p=>owner.tasks.some(t=>t.id===p.threadId && active(t)) || (owner.brainThreadId && p.threadId===owner.brainThreadId));
    return {...result,index,...(result.bot ? {lineCount:counts()[id]} : {}),waiting:waiting.map(p=>p.threadId),live:brainLive()[id] ?? null};
  }
  if (a.kind === "stop_turn") return stopLocalTurn(a.id);
  if (a.kind === "create") return createLocal(a.name, a.request);
  if (a.kind === "save") {
    if (!a.id) throw Error("请更新目标机并另开网页，再创建 Bot");
    return saveLocal(a.settings, a.id, a.revision);
  }
  const b = bots().find(b => b.id === a.id) ?? await storage.read(a.id);
  if (!b) throw Error(stale);
  if (a.kind === "approval") {
    if (!b.tasks.some(t => t.id === a.task && t.linked && active(t)) && b.brainThreadId !== a.task) return [];
    return state.permissions.filter(p => p.threadId === a.task);
  }
  if (a.kind === "respond_approval") {
    const req = state.permissions.find(p => p.requestKey === a.requestKey);
    if (!req) throw Error("审批请求已失效或已处理");
    const allowed = b.tasks.some(t => t.id === req.threadId && t.linked && active(t)) || b.brainThreadId === req.threadId;
    if (!allowed) throw Error("该审批不属于当前 Bot");
    await respondPermission(a.requestKey, a.optionId);
    return true;
  }
  if (a.kind === "send" && (await storage.line(a.id,a.request))?.role === "user") return true;
  checkRevision(b, a.revision);
  switch (a.kind) {
    case "history": {
      const lines=await storage.page(b.id,a.revision,a.before);
      return earlier({...b,lines},"history",lines.length);
    }
    case "tasks": return earlier(b, a.kind, a.before);
    case "memory": return memoryPage(b, a.search, a.offset);
    case "remove": return removeLocal(a.id, a.revision);
    case "cancel": throw Error("请打开原工作会话停止工作。");

    case "send": {
      if (typeof a.request !== "string" || !requestPattern.test(a.request) ||
        typeof a.text !== "string" || a.text.length > 12000 || !Array.isArray(a.images) ||
        a.images.some(i => !i.data || i.uri)) throw Error("请检查消息和上传的附件");
      return new Promise<boolean>((resolve, reject) => {
        void sendLocal(a.id, a.text, a.override, a.request, a.images, a.revision, resolve, a.replyTo).then(resolve, reject);
      });
    }
    default:
      if (!await edit(a.id, bot => { checkRevision(bot, a.revision); changeBot(bot, a); })) throw Error(stale);
  }
}

function hostListener() {
  return listen<string>("starlink:bot-request", async ({payload: id}) => {
    if (!localBots()) return;
    const action = await invoke<Action>("starlink_claim_bot", {id}).catch(() => null);
    if (!action) return;
    let data, error;
    try { data = await serve(action); }
    catch (e) { error = e instanceof Error ? publicText(e.message).slice(0, 160) : "目标机无法完成操作"; }
    await invoke("starlink_finish_bot", {id, data: data ?? null, error}).catch(() => {});
  });
}

function revisionOf(id: string) {
  const b = getBotView(id);
  if (!b || b.id !== id) throw Error(stale);
  return b.revision;
}

export async function sync(id = botId()) {
  const session = remoteSession();
  if (!panel() || !session) return false;
  const current = () => panel() && remoteSession() === session && botId() === id;
  const next = await refresh(id, current);
  if (next === undefined || !current()) return false;
  clearRestoredApprovals(waiting());
  if (next !== id) setBotId(next);
  const open = openBotIds();
  // Reassigning a fresh array at every poll used to restart the panel's
  // watcher and clear the detail it had just received.
  if (next ? open.length !== 1 || open[0] !== next : open.length !== 0) {
    setOpenBotIds(next ? [next] : []);
  }
  if (next && !id) setCreatingPane(false);
  else if (!next) setCreatingPane(true);
  return true;
}

async function remote<T>(action: Action) {
  const session = remoteSession();
  try { return await ask<T>(action); }
  finally {
    if (session && session === remoteSession()) {
      if (action.kind === "create" || action.kind === "remove" || action.kind === "save") void refreshDirectory(true);
      // After creation select the returned ID, not the predecessor's detail.
      if (action.kind !== "create") await sync();
    }
    if (session !== remoteSession()) throw Error("目标机连接已变化，请重连并核对 Bot 列表后再试");
  }
}

export async function createBot(name: string, request: string) {
  const saved = localBots() ? await createLocal(name, request)
    : await remote<string>({kind: "create", name, request});
  select(saved);
}

export async function saveBot(settings: Changes, id: string, revision: number) {
  if (localBots()) return saveLocal(settings, id, revision);
  await remote({kind: "save", settings, id, revision});
}

export async function removeBot(id: string, revision: number) {
  if (localBots()) return removeLocal(id, revision);
  await remote({kind: "remove", id, revision});
  drafts.delete(id);
}

export async function change(id: string, action: Change) {
  if (localBots()) return edit(id, bot => changeBot(bot, action));
  await remote({...action, id, revision: revisionOf(id)});
}

export function send(
  id: string,
  text: string,
  override?: SessionProfile,
  request = uuid(),
  images: PromptImage[] = [],
  replyTo?: ReplyTarget,
  onAccepted?: () => void,
) {
  return localBots()
    ? sendLocal(id, text, override, request, images, undefined, ok => { if (ok) onAccepted?.(); }, replyTo)
    : remote<boolean>({kind: "send", id, revision: revisionOf(id), text, override, request, images, replyTo}).then(ok => {
        if (ok) onAccepted?.();
        return ok;
      });
}

// These cards came from the selected Host, not from local permission events.
// A fresh snapshot can prune them; disconnect discards all restored cards.
const restoredKeys = new Map<string, string>();
export function clearRestoredApprovals(waitingThreads: readonly string[] = []) {
  if (!restoredKeys.size) return;
  const keys = new Set<string>();
  for (const [key, thread] of restoredKeys) {
    if (waitingThreads.includes(thread)) continue;
    restoredKeys.delete(key);
    keys.add(key);
  }
  if (keys.size) setState(s => { s.permissions = s.permissions.filter(p => !keys.has(p.requestKey)); });
}

export async function restoreApproval(id: string, task: string) {
  const canRestore = () => readyToWrite(id) && waiting().includes(task);
  if (localBots() || !canRestore() || state.permissions.some(p => p.threadId === task)) return;
  const pending = await ask<PermissionRequest[]>({kind: "approval", id, task});
  if (!canRestore()) return;
  setState(s => {
    for (const p of pending) {
      if (p.threadId === task && !s.permissions.some(q => q.requestKey === p.requestKey)) {
        restoredKeys.set(p.requestKey, p.threadId);
        s.permissions.push(p);
      }
    }
  });
}

export async function respondBotApproval(id: string, requestKey: string, optionId: string) {
  if (localBots()) {
    await respondPermission(requestKey, optionId);
    return;
  }
  await remote<boolean>({ kind: "respond_approval", id, requestKey, optionId });
  restoredKeys.delete(requestKey);
  setState(s => { s.permissions = s.permissions.filter(p => p.requestKey !== requestKey); });
}

export function watchRemote() {
  let disposed = false, timer: number;
  let failures = 0;
  const poll = async () => {
    const ok = await sync();
    if (disposed) return;
    failures = ok ? 0 : Math.min(4, failures + 1);
    const fast = !document.hidden && !failures && (!!detail()?.pending || !!remoteLive());
    const base = document.hidden ? 8000 : fast ? 650 : 1800;
    const delay = Math.max(base, Math.min(30000, base * 2 ** failures));
    timer = window.setTimeout(poll, delay);
  };
  void poll();
  return () => { disposed = true; clearTimeout(timer); if (!panel() || !visibleRemote()) pauseViewer(); };
}

const manualNotice = "命令终端已创建。请打开工作会话检查草稿后手动发送，终端不提供结构化结果。";
const watched = (task: Task) => active(task) || task.phase === "waiting";

async function reconcile(id: string, snapshot: Task) {
  if ((snapshot.terminal === "command" && snapshot.phase === "waiting") || !watched(snapshot) || (busy.has(id) && snapshot.phase === "starting")) return;
  const found = await status(id, snapshot.id, snapshot.after);
  const grace = Date.now() - snapshot.started < (found?.worktree || found?.roaming || found?.terminal ? 90000 : 12000);
  const changed = found?.running && (snapshot.phase === "starting" || snapshot.phase === "waiting" || found.confirmed !== snapshot.confirmed || snapshot.attention !== found.attention);
  if (found?.terminal !== "command" && !found?.report && !changed && (found?.running || grace || (found && snapshot.phase === "waiting"))) return;
  let completedBg: { userText: string; answer: string } | undefined;
  await edit(id, bot => {
    const task = bot.tasks.find(t => t.id === snapshot.id);
    if (!task || task.request !== snapshot.request || task.after !== snapshot.after || !watched(task)) return false;
    if (found) { task.linked = true; task.confirmed = found.confirmed; task.attention = found.attention; }
    if (found?.terminal === "command") finish(bot, task, "waiting", manualNotice);
    else if (found?.report) {
      applyReport(bot, task, found.report);
      if (task.background && bot.remember && found.report.answer?.trim()) {
        const sourceLine = bot.lines.find(l => l.id === task.request && l.role === "user");
        if (sourceLine && !sourceLine.preference) {
          completedBg = { userText: sourceLine.text, answer: found.report.answer };
        }
      }
    }
    else if (found?.running) { if (task.phase !== "cancelling") task.phase = "running"; }
    else if (!grace) {
      finish(bot, task, "interrupted", "未找到运行中的轮次或完成记录。请核对工作会话，未自动重发。");
    } else return false;
  });
  if (completedBg) {
    void maybeExtractMemories(id, snapshot.request, completedBg.userText, completedBg.answer);
  }
}

// Observe even when the panel is closed. The native turn ledger survives lost
// events, reloads and app restarts. Never re-dispatch a pending request here.
export function watchBots() {
  let disposed = false;
  let off: (() => void) | undefined;
  let offRoutine: (() => void) | undefined;
  let timer: number;
  const poll = async () => {
    if (disposed || !localBots()) return;
    for (const bot of bots()) {
      for (const task of bot.tasks) {
        if (disposed || !localBots()) return;
        if (!watched(task)) continue;
        try { await reconcile(bot.id, task); }
        catch (e) { console.warn("Bot 工作核对失败", e); }
      }
    }
    if (!disposed) timer = window.setTimeout(poll, 1200);
  };
  void storage.index().then(async index=>{
      if(disposed || !localBots()) return;
      setHostIndex(index);
      setLocalDirectoryReady(true);
      if (panel() && !botId()) {
        const first = index[0]?.id ?? "";
        setBotId(first);
        if (first && !openBotIds().length) setOpenBotIds([first]);
      }
      // No history in the directory query. Only rehydrate open or active work.
      const open = new Set(openBotIds());
      for(const row of index) {
        if(disposed || !localBots()) return;
        if(row.wake || open.has(row.id)) await storage.read(row.id);
      }
      for (const bot of bots()) {
        await edit(bot.id, b => retireLegacyCoordination(b) ? undefined : false).catch(notifyError);
        if (bot.memory.some(m => m.expiresAt && m.expiresAt <= Date.now())) {
          await edit(bot.id, b => { expire(b); }).catch(notifyError);
        }
        if (bot.pending && !busy.has(bot.id)) await edit(bot.id, b => {
          if (!b.pending || b.pending !== bot.pending || busy.has(bot.id)) return false;
          delete b.pending;
          line(b, "assistant", "上一次对话已中断，未重新派发。");
        }).catch(notifyError);
      }
      if (disposed || !localBots()) return;
      off = await hostListener().catch(() => undefined);
      offRoutine = await listen<{
        botId: string; taskId: string; taskName: string; runId: string;
        status: string; summary: string; threadId?: string; draftOnly?: boolean;
      }>("bot:routine-report", async ({ payload }) => {
        if (disposed || !localBots() || !payload?.botId) return;
        const badge = payload.status === "failed" ? "异常" : payload.draftOnly ? "草稿待确认" : "已完成";
        const body = `[定时巡检 · ${payload.taskName}] ${badge}\n${payload.summary || "无摘要"}`;
        await edit(payload.botId, b => {
          line(b, "assistant", body, payload.threadId || undefined);
          const last = b.lines[b.lines.length - 1];
          last.workUpdate = payload.status === "failed" ? "failed" : "done";
        }).catch(() => {});
      }).catch(() => undefined);
      if (disposed) { off?.(); offRoutine?.(); return; }
      void poll();
  }).catch(notifyError);
  return () => { disposed = true; hostGeneration++; browsingHistory.clear(); activeTurnCancels.clear(); setBrainLive({}); off?.(); offRoutine?.(); clearTimeout(timer); setHostIndex([]);setCounts({});setLocalDirectoryReady(false); setBots([]); setOpenBotIds([]); setCreatingPane(false); recent.clear(); creating.clear(); };
}
