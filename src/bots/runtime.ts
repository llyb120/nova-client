import { hostStore, type Summary } from "./hostStore";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { createSignal } from "solid-js";
import { newBrowserUuid as uuid } from "../browserUuid";
import { changeBot, checkRevision, earlier, memoryPage, snapshot, stale, type Action, type Change, type View } from "./exchange";
import { ask, detail, drafts, entries, pauseViewer, refresh, refreshDirectory, readyToWrite, remoteSession, visibleRemote, waiting } from "./viewer";
import { expire, ingestExtractedMemories, prepareBook, type ExtractedMemoryCandidate } from "./memory";
import { api } from "../ipc";
import { isStarlinkActive } from "../starlink/bridge";
import { isTauriRuntime } from "../starlink/env";
import { showToast, state, setState, sendPromptTo, respondPermission, createTerminalThread } from "../store";
import { resolveSimpleModeTarget } from "../simpleMode";
import { startNewSession, terminalMenu, type SessionProfile } from "../newSession";
import { enqueuePrompt, failedQueueIds, queuedPrompts, releasePromptQueue } from "../promptQueue";
import { enqueueTerminalPrompt, terminalQueueFailedIds, terminalQueuedPrompts } from "../terminalPromptQueue";
import { getTerminalGroup } from "../terminalSessions";
import type { AgentKind, PromptImage, PermissionRequest } from "../types";
import { projectTerminal } from "./terminalStatus";
import { buildRouting, referencedId, routePacket, sessionNameInInput, sessionTitleMatches, type RouteChoice, type RoutingContext } from "./routing";
import {
  active, appendInput, applyReport, decide, finish, hasWorkTarget, line, newBot, publicText,
  sensitive, workInput, workUpdate, retireLegacyCoordination, taskMatter,
  type Bot, type BotBrainConfig, type BotSettings, type ChatLine, type Decision, type ReplyTarget, type Task, type WorkStatus,
} from "./conversation";

export const localBots = () => isTauriRuntime() && !isStarlinkActive();
export const [localDirectoryReady, setLocalDirectoryReady] = createSignal(false);
export const [bots, setBots] = createSignal<Bot[]>([]);
export const [openBotIds, setOpenBotIds] = createSignal<string[]>([]);
export const [creatingPane, setCreatingPane] = createSignal(false);
export const [botId, setBotId] = createSignal("");
export const [collapsed, setCollapsed] = createSignal(false);
export const [brainLivePhase, setBrainLivePhase] = createSignal<Record<string, string>>({});
function setBotBrainPhase(id: string, phase?: string) {
  setBrainLivePhase(prev => {
    if (!phase) {
      if (!(id in prev)) return prev;
      const next = { ...prev };
      delete next[id];
      return next;
    }
    return prev[id] === phase ? prev : { ...prev, [id]: phase };
  });
}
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
export const current = (): View | undefined => getBotView(botId());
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

function inferWorkCwd(bot: Bot, input: string, decisionCwd?: string): string {
  const direct = decisionCwd?.trim();
  if (direct) return direct;
  const configured = bot.profile?.cwd?.trim();
  if (configured) return configured;
  const lower = input.toLowerCase();
  const candidates = [...state.threads]
    .filter(t => !t.subagent && !t.botBrain && t.cwd?.trim())
    .sort((a, b) => (b.updatedAt ?? 0) - (a.updatedAt ?? 0));
  // Match by folder basename or repo keyword in user input (e.g. "nova" -> D:\code\nova-client-master)
  for (const t of candidates) {
    const base = t.cwd.trim().replace(/[\\/]+$/, "").split(/[\\/]/).pop()?.toLowerCase() ?? "";
    if (!base) continue;
    const tokens = base.split(/[-_.\s]+/).filter(tok => tok.length >= 3);
    if (lower.includes(base) || tokens.some(tok => lower.includes(tok))) {
      return t.cwd.trim();
    }
  }
  return candidates[0]?.cwd?.trim() ?? "";
}

function inferDefaultExecutor(bot: Bot): Partial<SessionProfile> | undefined {
  const brainProfile = bot.brain?.profile;
  if (bot.brain?.mode === "cli" && brainProfile?.terminalMenuId) {
    const preset = terminalMenu(brainProfile.terminalMenuId);
    if (preset && preset.mode !== "command") {
      return { agentKind: "lyra", model: preset.model || "", terminalMenuId: preset.id };
    }
  }
  if (bot.brain?.mode === "lyra" && brainProfile?.model?.trim()) {
    return {
      agentKind: "lyra",
      model: brainProfile.model.trim(),
      reasoningEffort: brainProfile.reasoningEffort || "",
      terminalMenuId: "",
    };
  }
  if (state.settings?.simpleMode) {
    const managed = resolveSimpleModeTarget(state.modelOptions.lyra?.serverSceneModels);
    if (managed.model) return { ...managed, simple: true };
  }
  // Fallback to Nova's currently configured Lyra default model or most recent ordinary Lyra thread
  const lyraOpt = state.modelOptions.lyra?.configOptions?.find(o => o.id === "model");
  const defaultModel = lyraOpt?.currentValue || lyraOpt?.options?.[0]?.value;
  if (defaultModel) {
    return { agentKind: "lyra", model: defaultModel, terminalMenuId: "" };
  }
  const recentLyra = [...state.threads]
    .filter(t => !t.subagent && !t.botBrain && t.agentKind === "lyra" && t.model?.trim())
    .sort((a, b) => (b.updatedAt ?? 0) - (a.updatedAt ?? 0))[0];
  if (recentLyra?.model) {
    return { agentKind: "lyra", model: recentLyra.model, terminalMenuId: "" };
  }
  const lw = state.settings?.sceneModels?.lightweight?.find(m => m.agentKind === "lyra" && m.model?.trim());
  if (lw?.model?.trim()) {
    return { agentKind: "lyra", model: lw.model.trim(), terminalMenuId: "" };
  }
  return undefined;
}

function startProfile(bot: Bot, override?: SessionProfile, input = "", decisionCwd?: string): SessionProfile | undefined {
  if (override) return hasWorkTarget({profile: override}) ? override : undefined;
  const inferredCwd = inferWorkCwd(bot, input, decisionCwd);
  if (hasWorkTarget(bot)) {
    const base = sessionProfile(bot);
    return decisionCwd?.trim() ? { ...base, cwd: decisionCwd.trim(), freshScratch: false } : base;
  }
  const exec = inferDefaultExecutor(bot);
  if (!exec) return;
  return {
    ...sessionProfile(bot),
    ...exec,
    cwd: inferredCwd,
    freshScratch: !inferredCwd,
  };
}

async function status(botId: string, threadId: string, after: number) {
  if (!localBots()) throw Error("Bot 仅可在本机使用");
  const bot = bots().find(b => b.id === botId);
  const task = bot?.tasks.find(t => t.id === threadId);
  const input = bot?.lines.find(l => l.id === task?.request && l.role === "user")?.text;
  const expected = task?.dispatchedText ?? (input ? workInput(input) : undefined);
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
  const resolvedProfile = decision.action === "start" ? startProfile(snapshot, override, input, decision.cwd) : undefined;
  const preset = decision.action === "start" && resolvedProfile ? terminalMenu(resolvedProfile.terminalMenuId) : undefined;
  const workText = workInput(input, decision.brief, decision.acceptance);

  const saved = await edit(id, bot => {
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
          "还没派发。点「本次新建会话」选目录、模型或终端，再发送原请求；也可以在管理里设置默认会话。",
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
    task.request = request;
    task.dispatchedText = workText;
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
    if (continuing) {
      const adopt = !!adoptingThread;
      const claimed = await invoke<boolean>(
        "claim_bot_input",
        adopt
          ? { botId: id, threadId: task.id, requestId: request, adopt: true }
          : { botId: id, threadId: task.id, requestId: request },
      );
      if (!claimed) return true;
      if (!localBots()) throw Error("请返回本机");
      if (task.terminal) {
        enqueueTerminalPrompt(task.id, workText, images, request);
      } else if (before?.running || adoptingThread?.running) {
        enqueuePrompt(task.id, workText, images, request);
      } else {
        await sendPromptTo(task.id, workText, images).finally(() => releasePromptQueue(task.id));
      }
    } else {
      const threadId = await startNewSession(resolvedProfile!, { text: workText, images }, { botId: id, requestId: request });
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
      workUpdate(bot, work, "dispatch", continuing
        ? `已把补充交给原会话「${work.title}」。`
        : work.terminal === "command" ? `已创建「${work.title}」。${manualNotice}`
          : `已开 Nova 会话「${work.title}」处理。`);
      if (work.terminal === "command") { work.phase = "waiting"; }
      else if (receipt?.report) applyReport(bot, work, receipt.report);
      else if (receipt?.running) work.phase = "running";
    });
    return true;
  } catch (error) {
    const message = publicText(String(error)).slice(0, 180);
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
  working: "CLI 大脑思考中…",
  tool_use: "CLI 大脑正在调用工具检查…",
  reviewing: "CLI 大脑正在整理回复…",
  error: "CLI 大脑遇到异常…",
};

function buildCliBrainPrompt(bot: Bot, input: string, isSeed: boolean, extraPacket?: Record<string, unknown>) {
  const parts: string[] = [];
  if (isSeed) {
    parts.push(
      `你是「${bot.name}」，用户的长期个人 Bot 对话大脑。`,
      "平时直接用自然中文回复用户，先给结论再补充要点。",
      "如果你判断需要派发新工作会话、续接已有工作会话、或弹出结构化补充表单，请在回复末尾附带一个代码块：",
      "```nova-action",
      '{"action":"start"|"continue"|"ask","title":"简短标题","brief":"给执行器的背景和范围","acceptance":"验收标准","threadId":"续接时填","reply":"给用户的简短说明"}',
      "```",
      "纯讨论、闲聊、或你已经直接检查并回答完毕时，不需要附带 nova-action 代码块。",
    );
    if (bot.memory.length) {
      const mem = bot.memory.slice(-16).map(m => `- [${m.kind}${m.scope ? "/" + m.scope : ""}] ${m.key}: ${m.value}`).join("\n");
      parts.push("【已记住的长期偏好与事实】\n" + mem);
    }
  }
  const noteList = bot.matterNotes ? Object.values(bot.matterNotes).sort((a, b) => b.updatedAt - a.updatedAt).slice(0, 6) : [];
  if (noteList.length) {
    const notes = noteList.map(n => `- ${n.title}: ${n.summary}${n.nextStep ? `（下一步：${n.nextStep}）` : ""}`).join("\n");
    parts.push("【当前事项工作笔记】\n" + notes);
  }
  if (extraPacket && Object.keys(extraPacket).length) {
    parts.push("【上下文线索】\n" + JSON.stringify(extraPacket));
  }
  parts.push("【用户消息】\n" + input);
  return parts.join("\n\n");
}

async function waitCliBrainReply(botId: string, threadId: string, beforeTurns: number, timeoutMs = 180_000): Promise<string> {
  const deadline = Date.now() + timeoutMs;
  let sawRunning = false;
  let lastText = "";
  let stableCount = 0;
  try {
    while (Date.now() < deadline && localBots()) {
      const [turns, live] = await Promise.all([
        api.getAgyTerminalTurns(threadId).catch(() => []),
        api.getTerminalCliState(threadId).catch(() => null),
      ]);
      const tab = getTerminalGroup("thread:" + threadId).tabs()[0];
      const livePhase = live?.phase ?? "";
      if (livePhase && CLI_PHASE_LABELS[livePhase]) setBotBrainPhase(botId, CLI_PHASE_LABELS[livePhase]);
      else setBotBrainPhase(botId, "CLI 大脑处理中…");

      const running = !!live && (livePhase === "working" || livePhase === "tool_use" || livePhase === "reviewing");
      if (running) sawRunning = true;

      const latest = turns.length > beforeTurns ? turns[turns.length - 1] : undefined;
      const text = (latest?.response ?? "").trim();
      if (text) {
        if (text === lastText && !running) {
          stableCount += 1;
          if (stableCount >= 2 || livePhase === "idle") return text;
        } else {
          lastText = text;
          stableCount = 0;
        }
      } else if (sawRunning && livePhase === "error") {
        throw Error("CLI 大脑执行失败，可打开底层会话查看详情。");
      } else if (tab?.status() === "exited" && !text) {
        throw Error("CLI 大脑会话已退出，请重新发送或切换大脑配置。");
      }
      await new Promise(r => window.setTimeout(r, 700));
    }
    if (lastText) return lastText;
    throw Error("CLI 大脑响应超时，可打开底层会话查看进度。");
  } finally {
    setBotBrainPhase(botId, undefined);
  }
}

function buildLyraBrainPrompt(bot: Bot, input: string, isSeed: boolean, extraPacket?: Record<string, unknown>) {
  const parts: string[] = [];
  if (isSeed) {
    parts.push(
      `你是「${bot.name}」，用户的长期个人 Bot 对话大脑，直接运行在 Nova 原生 Lyra 会话引擎上。`,
      "平时直接用自然中文回复用户，先给结论再补充要点，支持 Markdown 排版。",
      "核心原则（一步到位）：",
      "- 简单、一步到位的任务（例如看目录/文件、查 git 状态或日志、执行快速检查/简单命令、直接回答问题）请直接使用你原生的工具（read、bash 等）自己完成并给出清晰结果，不要反问“这是要派发的任务还是先讨论”。",
      "- 只有涉及较复杂的多步代码开发/改造需要独立工作会话，或需要续接已有工作会话、或缺少关键参数需要弹窗确认时，才在回复末尾附带一个代码块：",
      "```nova-action",
      '{"action":"start"|"continue"|"ask","title":"简短标题","cwd":"目标项目绝对路径（若已知）","brief":"给执行器的背景、约束与文件路径","acceptance":"验收标准（可选）","reply":"给用户的简短说明"}',
      "```",
      "纯讨论、闲聊、或你已经直接检查/执行完毕时，不需要附带 nova-action 代码块。",
    );
    if (bot.memory.length) {
      const mem = bot.memory.slice(-16).map(m => `- [${m.kind}${m.scope ? "/" + m.scope : ""}] ${m.key}: ${m.value}`).join("\n");
      parts.push("【已记住的长期偏好与事实】\n" + mem);
    }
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
  if (extraPacket && Object.keys(extraPacket).length) {
    parts.push("【上下文线索】\n" + JSON.stringify(extraPacket));
  }
  parts.push("【用户消息】\n" + input);
  return parts.join("\n\n");
}

async function waitLyraBrainReply(
  botId: string,
  threadId: string,
  afterItemId: number,
  timeoutMs = 180_000,
): Promise<string> {
  let deadline = Date.now() + timeoutMs;
  try {
    setBotBrainPhase(botId, "思考中…");
    while (Date.now() < deadline && localBots()) {
      const pendingPerm = state.permissions.find(p => p.threadId === threadId);
      if (pendingPerm) {
        setBotBrainPhase(botId, `等待你确认：${pendingPerm.toolCall?.title || "执行操作"}…`);
        // Do not time out while waiting on user approval in chat
        deadline = Math.max(deadline, Date.now() + 30_000);
      }
      const thread = await api.getThread(threadId).catch(() => null);
      if (thread) {
        const fresh = thread.items.filter(item => item.id > afterItemId);
        if (!pendingPerm && fresh.length) {
          const latest = fresh[fresh.length - 1];
          if (latest.type === "tool") {
            setBotBrainPhase(botId, `正在执行：${latest.title || latest.kind || "工具"}…`);
          } else if (latest.type === "thought") {
            setBotBrainPhase(botId, "思考中…");
          } else if (latest.type === "assistant") {
            setBotBrainPhase(botId, "正在整理回复…");
          }
        }
        const turnIndex = fresh.findIndex(item => item.type === "turn");
        if (turnIndex >= 0) {
          const turn = fresh[turnIndex];
          if (turn.type === "turn" && turn.stopReason === "cancelled") {
            throw Error("对话已取消");
          }
          const slice = fresh.slice(0, turnIndex);
          const answer = slice
            .filter((item): item is Extract<typeof item, { type: "assistant" }> => item.type === "assistant")
            .map(item => item.text.trim())
            .filter(Boolean)
            .join("\n\n");
          if (answer) return answer;
          const errItem = [...slice].reverse().find(item => item.type === "system" && item.level === "error");
          if (errItem && errItem.type === "system") throw Error(errItem.text);
          throw Error("Bot 未返回可用的回答");
        }
      }
      await new Promise(r => window.setTimeout(r, 450));
    }
    throw Error("Bot 响应超时，请稍后重试。");
  } finally {
    setBotBrainPhase(botId, undefined);
  }
}

async function runBotBrain(
  bot: Bot,
  request: string,
  input: string,
  images: PromptImage[],
  extraPacket?: Record<string, unknown>,
): Promise<{ raw: string; modelLabel: string }> {
  const brain = bot.brain;

  if (brain?.mode === "cli") {
    const preset = terminalMenu(brain.profile?.terminalMenuId);
    if (!preset || !preset.mode || preset.mode === "command") {
      throw Error("Bot 配置的 CLI 终端预设不可用，请在管理中重新选择大脑。");
    }
    setBotBrainPhase(bot.id, `正在唤醒 ${preset.name}…`);
    let threadId = bot.brainThreadId;
    let beforeTurns = 0;
    if (threadId) {
      const existing = await api.getAgyTerminalTurns(threadId).catch(() => null);
      if (!existing) threadId = undefined;
      else beforeTurns = existing.length;
    }
    if (!threadId) {
      const cwd = brain.profile?.cwd?.trim() || bot.profile?.cwd?.trim() || bot.cwd?.trim() || inferWorkCwd(bot, input) || await api.scratchDir();
      const seedPrompt = buildCliBrainPrompt(bot, input, true, extraPacket);
      threadId = await createTerminalThread(cwd, preset, { text: seedPrompt, images }, null, null, undefined);
      await invoke("bot_mark_brain_thread", { threadId }).catch(() => {});
      await edit(bot.id, b => { b.brainThreadId = threadId; }).catch(() => {});
    } else {
      const turnPrompt = buildCliBrainPrompt(bot, input, false, extraPacket);
      enqueueTerminalPrompt(threadId, turnPrompt, images, request);
    }
    const raw = await waitCliBrainReply(bot.id, threadId, beforeTurns);
    return { raw, modelLabel: `CLI · ${preset.name}` };
  }

  // Native Lyra session engine for both custom Lyra and default lightweight brains
  let model = "";
  let reasoningEffort: string | null = null;
  let modelLabel = "";
  if (brain?.mode === "lyra" && brain.profile?.model?.trim()) {
    model = brain.profile.model.trim();
    reasoningEffort = brain.profile.reasoningEffort?.trim() || null;
    modelLabel = reasoningEffort ? `${model} · ${reasoningEffort}` : model;
  } else {
    model = await invoke<string>("personal_bot_lightweight").catch(e => { throw Error(String(e)); });
    if (!model || !localBots()) throw Error("请检查目标机「设置 → 场景模型 → 轻量化」");
    modelLabel = model;
  }

  let threadId = bot.brainThreadId;
  let afterItemId = 0;
  let isSeed = false;
  if (threadId) {
    const existing = await api.getThread(threadId).catch(() => null);
    if (
      existing
      && existing.agentKind === "lyra"
      && !existing.terminalThread
      && (existing.model || "") === model
      && (existing.reasoningEffort || null) === reasoningEffort
    ) {
      afterItemId = existing.items.at(-1)?.id ?? 0;
    } else {
      threadId = undefined;
    }
  }
  if (!threadId) {
    const cwd = brain?.profile?.cwd?.trim()
      || bot.profile?.cwd?.trim()
      || bot.cwd?.trim()
      || inferWorkCwd(bot, input)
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
    }).catch(() => {});
  }
  const promptText = buildLyraBrainPrompt(bot, input, isSeed, extraPacket);
  await api.sendPrompt(threadId, promptText, images);
  const raw = await waitLyraBrainReply(bot.id, threadId, afterItemId);
  return { raw, modelLabel };
}

async function maybeExtractMemories(botId: string, sourceLineId: string, userText: string, assistantText: string) {
  try {
    if (!localBots() || userText.length < 12) return;
    const bot = bots().find(b => b.id === botId);
    if (!bot?.remember) return;
    const model = await invoke<string>("personal_bot_lightweight").catch(() => "");
    if (!model) return;
    const transcript = `用户：${userText.slice(0, 600)}\nBot：${assistantText.slice(0, 600)}`;
    const raw = await invoke<string>("personal_bot_summarize", {
      systemPrompt: '从对话中提取值得长期记住的用户偏好、项目路径或事实，仅返回 JSON：{"memories":[{"kind":"preference"|"fact"|"constraint","scope":"global"|"project","key":"简短键","value":"具体值"}]}；无可沉淀内容返回 {"memories":[]}。',
      input: transcript,
    }).catch(() => "");
    if (!raw) return;
    const match = raw.match(/\{[\s\S]*\}/);
    if (!match) return;
    const parsed = JSON.parse(match[0]) as { memories?: ExtractedMemoryCandidate[] };
    if (!Array.isArray(parsed.memories) || !parsed.memories.length) return;
    await edit(botId, b => {
      if (!b.remember) return false;
      const added = ingestExtractedMemories(b, parsed.memories!, sourceLineId);
      if (!added) return false;
    }).catch(() => {});
  } catch {
    // Non-blocking best-effort memory extraction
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
  let request = "";
  let durable = false;
  const initial: { route?: RoutingContext } = {};
  try {
    if(await storage.line(id,requestId)) return false;
    const historical = replyTo?.kind==="message" ? await storage.line(id,replyTo.id) : null;
    // Pre-check lightweight scene only when the Bot uses the default lightweight brain.
    const currentBot = bots().find(b => b.id === id);
    if (!currentBot?.brain || currentBot.brain.mode === "lightweight") {
      const lw = await invoke<string>("personal_bot_lightweight").catch(e => { throw Error(String(e)); });
      if (!lw || !localBots()) throw Error("请检查目标机「设置 → 场景模型 → 轻量化」");
    }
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
    let model = "";
    let decision: Decision;
    if (userLine?.preference) {
      decision = { action: "chat", reply: "已更新私人记忆。", title: "" };
    } else {
      const brainResult = await runBotBrain(snapshot, request, input, images, extraPacket);
      model = brainResult.modelLabel;
      decision = decide(brainResult.raw, input, undefined, reference, route);
    }

    if (decision.action === "chat") {
      await edit(id, bot => {
        if (bot.pending !== request) return false;
        delete bot.pending;
        line(bot, "assistant", decision.reply);
        const lastLine = bot.lines[bot.lines.length - 1];
        lastLine.chatModel = model;
        if (decision.form) lastLine.askForm = decision.form;
        if (decision.choices?.length) lastLine.routeChoices = { request, candidates: decision.choices, hasAttachments: images.length > 0 };
        const entry = bot.lines.find(item => item.id === request && item.role === "user");
        if (entry && images.length) entry.filesForwarded = true;
        // Topic references only ground later supplements for this Bot's work.
        if (entry && !decision.choices && !entry.preference) {
          const topic = referencedId(reference) ?? (route.matches.length === 1 ? route.matches[0].id : undefined);
          if (topic && bot.tasks.some(task => task.id === topic && task.linked)) entry.topicTask = topic;
        }
        bot.context.push({ role: "assistant", content: decision.reply });
      });
      if (!userLine?.preference && snapshot.remember) {
        void maybeExtractMemories(id, request, input, decision.reply);
      }
      return true;
    }

    const dispatchReference = decision.action === "continue" && decision.resolved?.kind === "session"
      ? userReference(snapshot, decision.resolved) : reference;
    return await dispatchSingleTask(id, request, input, model, decision, override, images, dispatchReference);
  } catch (error) {
    if (!durable) throw error;
    const message = publicText(String(error)).slice(0, 180);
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
        line(bot, "assistant", message + "。未派发工作。");
      }
    });
    return true;
  } finally { busy.delete(id); }
}

// Called only after the native one-shot claim, never from event contents.
async function serve(a: Action) {
  if (!localBots()) throw Error(stale);
  if (a.kind === "index") return visibleIndex();
  if (a.kind === "read") {
    const index=visibleIndex(), id=(index.find(row=>row.id===a.id) ?? index[0])?.id;
    if (!id) return {index,waiting:[]};
    const owner=bots().find(b=>b.id===id) ?? await storage.read(id);
    if(!owner) throw Error(stale);
    const result=snapshot([owner],id,a.id===id?a.revision:undefined);
    const waiting=state.permissions.filter(p=>owner.tasks.some(t=>t.id===p.threadId && active(t)) || (owner.brainThreadId && p.threadId===owner.brainThreadId));
    return {...result,index,...(result.bot ? {lineCount:counts()[id]} : {}),waiting:waiting.map(p=>p.threadId)};
  }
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
) {
  return localBots() ? sendLocal(id, text, override, request, images, undefined, undefined, replyTo)
    : remote<boolean>({kind: "send", id, revision: revisionOf(id), text, override, request, images, replyTo});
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
    const delay = Math.max(document.hidden ? 8000 : 1800, Math.min(30000, 1800 * 2 ** failures));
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
  await edit(id, bot => {
    const task = bot.tasks.find(t => t.id === snapshot.id);
    if (!task || task.request !== snapshot.request || task.after !== snapshot.after || !watched(task)) return false;
    if (found) { task.linked = true; task.confirmed = found.confirmed; task.attention = found.attention; }
    if (found?.terminal === "command") finish(bot, task, "waiting", manualNotice);
    else if (found?.report) applyReport(bot, task, found.report);
    else if (found?.running) { if (task.phase !== "cancelling") task.phase = "running"; }
    else if (!grace) {
      finish(bot, task, "interrupted", "未找到运行中的轮次或完成记录。请核对工作会话，未自动重发。");
    } else return false;
  });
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
  return () => { disposed = true; hostGeneration++; browsingHistory.clear(); off?.(); offRoutine?.(); clearTimeout(timer); setHostIndex([]);setCounts({});setLocalDirectoryReady(false); setBots([]); setOpenBotIds([]); setCreatingPane(false); recent.clear(); creating.clear(); };
}
