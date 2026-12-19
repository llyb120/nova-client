import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { createSignal } from "solid-js";
import { newBrowserUuid as uuid } from "../browserUuid";
import { botIndex, changeBot, checkRevision, earlier, memoryPage, snapshot, stale, type Action, type Change, type View } from "./exchange";
import { ask, detail, drafts, entries, pauseViewer, refresh, refreshDirectory, remoteSession } from "./viewer";
import { expire, prepareBook } from "./memory";
import { api } from "../ipc";
import { isStarlinkActive } from "../starlink/bridge";
import { isTauriRuntime } from "../starlink/env";
import { enabledAgentKinds, lastUsed, modelChoices, showToast, state, setState, sendPromptTo } from "../store";
import { resolveSimpleModeTarget } from "../simpleMode";
import { startNewSession, terminalMenu, type SessionProfile } from "../newSession";
import { enqueuePrompt, failedQueueIds, queuedPrompts, removeQueuedPrompt, releasePromptQueue } from "../promptQueue";
import { enqueueTerminalPrompt, terminalQueueFailedIds, terminalQueuedPrompts, removeTerminalQueuedPrompt, holdTerminalPromptQueue } from "../terminalPromptQueue";
import { getTerminalGroup, sendTerminalCancel } from "../terminalSessions";
import type { AgentKind, PromptImage, PermissionRequest } from "../types";
import { projectTerminal } from "./terminalStatus";
import {
  active, appendInput, applyReport, decide, finish, hasWorkTarget, line, newBot, publicText, selectedTask,
  sensitive, workInput,
  type AskForm, type Bot, type BotSettings, type Decision, type Packet, type ReplyTarget,
  type Task, type TaskChain, type WorkspaceContext, type WorkspaceSessionSummary, type WorkStatus,
} from "./conversation";

export const localBots = () => isTauriRuntime() && !isStarlinkActive();
export const [bots, setBots] = createSignal<Bot[]>([]);
export const [openBotIds, setOpenBotIds] = createSignal<string[]>([]);
export const [creatingPane, setCreatingPane] = createSignal(false);
export const [botId, setBotId] = createSignal("");
export const [collapsed, setCollapsed] = createSignal(false);
export const panel = () => openBotIds().length > 0 || creatingPane();
export function setPanel(open: boolean) {
  if (!open) {
    setOpenBotIds([]);
    setCreatingPane(false);
    setCollapsed(false);
    return;
  }
  setCollapsed(false);
  if (openBotIds().length > 0 || creatingPane()) return;
  const first = botId() || directory()[0]?.id || "";
  if (first) {
    setBotId(first);
    setOpenBotIds([first]);
  } else {
    setCreatingPane(true);
  }
}
export const available = () => localBots() || !!remoteSession();
export const directory = () => localBots() ? bots() : entries();
export const getBotView = (id: string): View | undefined => localBots()
  ? bots().find(b => b.id === id)
  : remoteSession() && detail()?.id === id ? detail() : undefined;
export const current = (): View | undefined => getBotView(botId());
export const notifyError = (e: unknown) => showToast(String(e));

let database: Promise<IDBDatabase> | undefined;
function open() {
  if (!localBots()) throw Error("仅主窗口可访问本机 Bot");
  return database ??= new Promise((resolve, reject) => {
    const request = indexedDB.open("nova-personal-bots", 1);
    request.onupgradeneeded = () => request.result.createObjectStore("bots", { keyPath: "id" });
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

// Each read/modify/write is one transaction against a single Bot ID. The model
// and worker run outside the transaction, guarded by the committed request ID.
async function edit(id: string, change: (bot: Bot) => void | false, create?: Bot, remove = false) {
  const db = await open();
  return new Promise<Bot | null>((resolve, reject) => {
    const tx = db.transaction("bots", "readwrite");
    const store = tx.objectStore("bots");
    const request = store.get(id);
    let saved: Bot | null = null;
    request.onsuccess = () => {
      try {
        if (!localBots()) throw Error(stale);
        // Replaying a create after a lost ACK must never replace the record.
        if (create && request.result) {
          if (request.result.name !== create.name) throw Error(stale);
          saved = request.result;
          return;
        }
        const bot: Bot = request.result ?? create;
        if (!bot || bot.id !== id) return;
        prepareBook(bot);
        if (change(bot) === false) return;
        bot.revision++;
        if (remove) store.delete(id);
        else store.put(bot);
        saved = bot;
      } catch (e) { tx.abort(); reject(e); }
    };
    tx.onabort = () => reject(tx.error ?? Error("本地保存失败"));
    tx.oncomplete = () => {
      if (saved && localBots()) setBots(list => {
        const rest = list.filter(b => b.id !== id);
        if (remove) return rest;
        return rest.length === list.length ? [...list, saved!] : list.map(b => b.id === id ? saved! : b);
      });
      resolve(saved);
    };
  });
}

export function select(id: string) {
  const resolved = id || (localBots() ? bots()[0]?.id : directory()[0]?.id) || "";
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

type Changes = Pick<BotSettings, "name" | "remember" | "profile">;

async function saveLocal(settings: Changes, id: string, revision: number) {
  const { name, profile, remember } = settings;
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
  if (botId() === id) setBotId(bots()[0]?.id ?? "");
}

export function sessionProfile(bot: BotSettings): SessionProfile {
  return bot.profile ?? {
    cwd: bot.cwd ?? "", freshScratch: !bot.cwd, roam: null, terminalMenuId: undefined,
    quote: "", agentKind: bot.worker?.agentKind ?? "lyra", model: bot.worker?.model ?? "",
    mode: state.settings?.defaultMode ?? "build", reasoningEffort: bot.worker?.reasoningEffort ?? "",
  };
}

async function gatherWorkspaceContext(bot: Bot): Promise<WorkspaceContext> {
  let sessions: WorkspaceSessionSummary[] = [];
  let projects: Array<{ path: string; name: string }> = [];
  try {
    const listed = await invoke<{ sessions?: WorkspaceSessionSummary[]; projects?: Array<{ path: string; name: string }> } | null>(
      "bot_list_sessions",
      { limit: 30 },
    );
    if (listed && Array.isArray(listed.sessions)) sessions = listed.sessions;
    if (listed && Array.isArray(listed.projects)) projects = listed.projects;
  } catch {
    // Fallback to renderer store state when command is unavailable (e.g. test fixtures).
  }
  if (!sessions.length && state.threads.length) {
    sessions = state.threads
      .filter(t => !t.subagent && !t.experienceThread)
      .slice(0, 30)
      .map(t => ({
        id: t.id,
        title: t.title,
        cwd: t.cwd,
        agentKind: t.agentKind,
        model: t.terminalConfig?.model || t.model || "",
        terminal: t.terminalConfig?.mode ?? null,
        running: t.running,
        updatedAt: t.updatedAt,
      }));
  }
  if (!projects.length && state.projects.length) {
    projects = state.projects.slice(0, 50).map(p => {
      const parts = p.path.split(/[\\/]/).filter(Boolean);
      return { path: p.path, name: parts.at(-1) || p.path };
    });
  }
  const availableModels: Array<{ agentKind: string; model: string; name?: string }> = [];
  for (const kind of enabledAgentKinds()) {
    for (const choice of modelChoices(kind)) {
      if (choice._meta?.["nova.ai/botUnavailable"]) continue;
      if (availableModels.length >= 24) break;
      availableModels.push({ agentKind: kind, model: choice.value, name: choice.name });
    }
  }
  const terminalMenus = (state.settings?.terminalMenuItems ?? [])
    .filter(m => m.name?.trim())
    .slice(0, 12)
    .map(m => ({ id: m.id, name: m.name, mode: m.mode, model: m.model || undefined }));
  const def = sessionProfile(bot);
  const defaultProfile = hasWorkTarget(bot)
    ? {
        cwd: def.cwd || undefined,
        agentKind: def.agentKind,
        model: def.model || undefined,
        terminalMenuId: def.terminalMenuId,
      }
    : undefined;
  return {
    sessions: sessions.length ? sessions : undefined,
    projects: projects.length ? projects : undefined,
    availableModels: availableModels.length ? availableModels : undefined,
    terminalMenus: terminalMenus.length ? terminalMenus : undefined,
    defaultProfile,
  };
}

function resolveAutonomousProfile(
  bot: Bot,
  hint: { cwd?: string; model?: string; agentKind?: string; terminalMenuId?: string },
  override?: SessionProfile,
): SessionProfile | null {
  if (override && hasWorkTarget({ profile: override })) return override;
  const base = sessionProfile(bot);
  const simple = !!state.settings?.simpleMode;
  if (simple) {
    const managed = resolveSimpleModeTarget(state.modelOptions.lyra?.serverSceneModels);
    if (!managed.model) return null;
    return {
      ...base,
      cwd: hint.cwd || base.cwd || "",
      freshScratch: !(hint.cwd || base.cwd),
      roam: null,
      terminalMenuId: undefined,
      agentKind: managed.agentKind,
      model: managed.model,
      simple: true,
    };
  }
  // If user configured a default profile on the Bot, honor it while letting Bot-inferred cwd fill in scratch.
  if (hasWorkTarget(bot)) {
    const cwd = hint.cwd || base.cwd;
    return { ...base, cwd, freshScratch: !cwd };
  }
  // Autonomous resolution from Bot hint -> lastUsed -> first available model.
  if (hint.terminalMenuId) {
    const preset = state.settings?.terminalMenuItems?.find(m => m.id === hint.terminalMenuId && m.name?.trim());
    if (preset) {
      const cwd = hint.cwd || base.cwd || state.projects[0]?.path || "";
      return {
        ...base,
        cwd,
        freshScratch: !cwd,
        terminalMenuId: preset.id,
        model: preset.model || "",
      };
    }
  }
  const kinds = enabledAgentKinds();
  const preferredKind: AgentKind =
    hint.agentKind && kinds.includes(hint.agentKind as AgentKind)
      ? (hint.agentKind as AgentKind)
      : kinds.includes("lyra")
        ? "lyra"
        : kinds[0] ?? "lyra";
  const choices = modelChoices(preferredKind).filter(c => !c._meta?.["nova.ai/botUnavailable"]);
  let resolvedKind: AgentKind = preferredKind;
  let model = "";
  if (hint.model) {
    if (!choices.length || choices.some(c => c.value === hint.model)) {
      model = hint.model;
    } else {
      for (const k of kinds) {
        const kChoices = modelChoices(k).filter(c => !c._meta?.["nova.ai/botUnavailable"]);
        if (kChoices.some(c => c.value === hint.model)) {
          resolvedKind = k;
          model = hint.model;
          break;
        }
      }
    }
  }
  if (!model) {
    const recentModel = lastUsed.model(resolvedKind);
    if (recentModel && (!choices.length || choices.some(c => c.value === recentModel))) {
      model = recentModel;
    } else if (choices.length) {
      model = choices[0].value;
    }
  }
  if (!model) return null;
  let lastProject = "";
  try { lastProject = localStorage.getItem("fd:lastNewThreadProject") || ""; } catch {}
  const cwd = hint.cwd || base.cwd || lastProject || state.projects[0]?.path || "";
  return {
    ...base,
    cwd,
    freshScratch: !cwd,
    agentKind: resolvedKind,
    model,
    terminalMenuId: undefined,
  };
}

function buildMissingConfigForm(ws: WorkspaceContext): AskForm {
  const fields: AskForm["fields"] = [];
  if (ws.projects?.length) {
    fields.push({
      id: "cwd",
      label: "目标项目目录",
      kind: "select",
      required: true,
      options: ws.projects.slice(0, 12).map(p => ({ label: `${p.name} (${p.path})`, value: p.path })),
    });
  } else {
    fields.push({
      id: "cwd",
      label: "目标项目目录",
      kind: "text",
      required: true,
      placeholder: "输入项目绝对路径（例如 /path/to/repo）",
    });
  }
  if (ws.availableModels?.length) {
    fields.push({
      id: "model",
      label: "执行模型",
      kind: "select",
      required: true,
      options: ws.availableModels.slice(0, 12).map(m => ({ label: m.name || m.model, value: m.model })),
    });
  }
  return {
    title: "补充任务执行配置",
    submitLabel: "确认并执行",
    fields,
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
const chainAdvancing = new Set<string>();

type QuickExecResult = { ok: boolean; exitCode: number; cwd: string; command: string; stdout: string; stderr: string };

async function runQuickExec(cwd: string, command: string): Promise<QuickExecResult> {
  return invoke<QuickExecResult>("bot_quick_exec", { cwd, command });
}

function formatQuickExecFallback(title: string, res: QuickExecResult): string {
  const head = `${title} · ${res.ok ? "完成" : `失败 (exit ${res.exitCode})`}`;
  const body = [res.stdout, res.stderr].filter(Boolean).join("\n").trim();
  return body ? `${head}\n${body.slice(0, 1200)}` : head;
}

async function dispatchSingleTask(
  id: string,
  request: string,
  input: string,
  model: string,
  decision: Extract<Decision, { action: "start" | "continue" }>,
  ws: WorkspaceContext,
  override?: SessionProfile,
  images: PromptImage[] = [],
  replyTo?: ReplyTarget,
  chain?: TaskChain,
  prevResult?: string,
) {
  const snapshot = bots().find(b => b.id === id);
  if (!snapshot) return false;
  const existingBotTask = decision.action === "continue"
    ? snapshot.tasks.find(t => t.id === decision.threadId)
    : undefined;
  const adoptingThread = decision.action === "continue" && !existingBotTask
    ? state.threads.find(t => t.id === decision.threadId && !t.subagent)
    : undefined;
  const continuing = decision.action === "continue" && (existingBotTask || adoptingThread);
  const before = existingBotTask
    ? await status(id, existingBotTask.id, existingBotTask.after)
    : null;
  const adoptedCursor = adoptingThread
    ? await invoke<{ cursor?: number }>("bot_inspect_session", { threadId: adoptingThread.id, maxItems: 1 })
        .then(r => (typeof r?.cursor === "number" ? r.cursor : 0))
        .catch(() => 0)
    : 0;
  const resolvedProfile = decision.action === "start"
    ? resolveAutonomousProfile(snapshot, decision, override)
    : override ?? sessionProfile(snapshot);
  const preset = decision.action === "start" && resolvedProfile ? terminalMenu(resolvedProfile.terminalMenuId) : undefined;
  const promptForWorker = decision.prompt?.trim() || input;
  const workText = workInput(
    promptForWorker,
    replyTo,
    chain ? { name: chain.name, step: chain.step, total: chain.total, prevResult } : undefined,
  );

  const saved = await edit(id, bot => {
    if (bot.pending && bot.pending !== request) return false;
    delete bot.pending;
    const respond = (answer: string, configureWork = false, askForm?: AskForm) => {
      line(bot, "assistant", answer);
      const last = bot.lines[bot.lines.length - 1];
      last.chatModel = model;
      if (configureWork) last.configureWork = true;
      if (askForm) last.askForm = askForm;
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
      } else if (adoptingThread) {
        if (state.permissions.some(p => p.threadId === adoptingThread.id)) {
          return respond("该会话正等待审批，请先在工作会话处理审批。");
        }
        const menuName = adoptingThread.terminalConfig?.menuItemId
          ? state.settings?.terminalMenuItems?.find(m => m.id === adoptingThread.terminalConfig?.menuItemId)?.name
          : undefined;
        task = {
          id: adoptingThread.id,
          title: decision.title || adoptingThread.title || "续聊会话",
          target: {
            agentKind: adoptingThread.agentKind,
            model: adoptingThread.terminalConfig?.model || adoptingThread.model || "",
          },
          terminal: adoptingThread.terminalConfig?.mode,
          menuId: adoptingThread.terminalConfig?.menuItemId,
          sessionName: menuName,
          phase: "starting",
          request,
          linked: true,
          adopted: true,
          started: Date.now(),
          after: adoptedCursor,
        };
        bot.tasks.push(task);
      } else {
        return respond("找不到对应的已有会话，请确认会话是否存在或让我为你新建工作会话。");
      }
    } else {
      if (!resolvedProfile || !hasWorkTarget({ profile: resolvedProfile })) {
        return respond(
          "当前还没有可用的工作模型，请选择或补充执行配置后我立即为你启动会话：",
          true,
          buildMissingConfigForm(ws),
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
      bot.tasks.push(task);
    }
    if (chain) task.chain = chain;
    bot.selected = task.id;
    task.request = request;
    task.dispatchedText = workText;
    task.phase = "starting";
    task.started = Date.now();
    bot.context.push({
      role: "assistant",
      content: JSON.stringify({ action: decision.action, title: task.title, threadId: task.id }),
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
    let completedForChain: Task | undefined;
    await edit(id, bot => {
      const work = bot.tasks.find(t => t.request === request);
      if (!work || work.phase !== "starting") return false;
      work.linked = true;
      work.confirmed = receipt?.confirmed;
      work.attention = receipt?.attention;
      if (work.terminal === "command") finish(bot, work, "waiting", manualNotice);
      else if (receipt?.report) {
        applyReport(bot, work, receipt.report);
        const nextPhase = work.phase as Task["phase"];
        if (work.chain?.next?.length) {
          if (nextPhase === "done") completedForChain = structuredClone(work);
          else if (nextPhase === "failed" || nextPhase === "cancelled" || nextPhase === "interrupted") {
            handleChainHalt(bot, work);
          }
        }
      } else if (receipt?.running) work.phase = "running";
    });
    if (completedForChain) void advanceChain(id, completedForChain);
    return true;
  } catch (error) {
    const message = publicText(String(error)).slice(0, 180);
    const work = bots().find(b => b.id === id)?.tasks.find(t => t.request === request);
    const observed = work && localBots() ? await status(id, work.id, work.after).catch(() => undefined) : undefined;
    let completedForChain: Task | undefined;
    await edit(id, bot => {
      const t = bot.tasks.find(x => x.request === request);
      if (!t) return false;
      if (observed) { t.linked = true; t.confirmed = observed.confirmed; }
      if (observed?.report) {
        applyReport(bot, t, observed.report);
        const nextPhase = t.phase as Task["phase"];
        if (t.chain?.next?.length) {
          if (nextPhase === "done") completedForChain = structuredClone(t);
          else if (nextPhase === "failed" || nextPhase === "cancelled" || nextPhase === "interrupted") {
            handleChainHalt(bot, t);
          }
        }
      } else if (observed?.running) {
        t.phase = "running";
      } else {
        finish(bot, t, observed === undefined ? "interrupted" : "failed", message + "\n未验证，未自动重试。");
        if (t.chain?.next?.length) handleChainHalt(bot, t);
      }
    });
    if (completedForChain) void advanceChain(id, completedForChain);
    return true;
  }
}

function handleChainHalt(bot: Bot, task: Task) {
  if (!task.chain?.next?.length) return;
  const remaining = task.chain.next.length;
  const { name, step, total } = task.chain;
  task.chain.next = [];
  line(bot, "assistant", `任务链「${name}」在第 ${step}/${total} 步停止，后续 ${remaining} 步未继续执行。`, task.id);
}

async function advanceChain(botId: string, completedTask: Task) {
  const chain = completedTask.chain;
  if (!chain || !chain.next.length || !localBots()) return;
  const lockKey = `${botId}:${chain.id}:${chain.step}`;
  if (chainAdvancing.has(lockKey)) return;
  chainAdvancing.add(lockKey);
  try {
    const bot = bots().find(b => b.id === botId);
    if (!bot) return;
    const prevLine = [...bot.lines].reverse().find(l => l.task === completedTask.id && l.role === "assistant");
    const prevResult = prevLine?.text ?? "";
    const steps = [...chain.next];
    let stepNum = chain.step;
    // Clear next on the completed task so reconcile never re-triggers it.
    await edit(botId, b => {
      const t = b.tasks.find(x => x.id === completedTask.id);
      if (t?.chain) t.chain.next = [];
    });
    const model = await invoke<string>("personal_bot_lightweight").catch(() => "");
    const ws = await gatherWorkspaceContext(bot);
    let lastSummary = prevResult;
    while (steps.length > 0 && localBots()) {
      const step = steps.shift()!;
      stepNum += 1;
      const nextChain: TaskChain = { id: chain.id, name: chain.name, step: stepNum, total: chain.total, next: [...steps] };
      if (step.action === "direct") {
        try {
          const res = await runQuickExec(step.cwd!, step.command!);
          const summary = formatQuickExecFallback(`任务链「${chain.name}」第 ${stepNum}/${chain.total} 步 · ${step.title}`, res);
          lastSummary = summary;
          await edit(botId, b => {
            line(b, "assistant", summary);
            b.context.push({ role: "assistant", content: summary });
          });
          if (!res.ok) {
            if (steps.length) {
              await edit(botId, b => {
                line(b, "assistant", `任务链「${chain.name}」在第 ${stepNum}/${chain.total} 步失败，后续 ${steps.length} 步已停止。`);
              });
            }
            return;
          }
          continue;
        } catch (err) {
          await edit(botId, b => {
            line(b, "assistant", `任务链「${chain.name}」第 ${stepNum}/${chain.total} 步执行失败：${publicText(String(err)).slice(0, 180)}`);
          });
          return;
        }
      }
      const nextReq = uuid();
      const nextDecision: Extract<Decision, { action: "start" | "continue" }> = step.action === "continue"
        ? {
            action: "continue",
            reply: "",
            title: step.title,
            threadId: step.threadId || completedTask.id,
            prompt: step.prompt || step.title,
          }
        : {
            action: "start",
            reply: "",
            title: step.title,
            cwd: step.cwd,
            model: step.model,
            agentKind: step.agentKind,
            terminalMenuId: step.terminalMenuId,
            prompt: step.prompt || step.title,
          };
      try {
        await dispatchSingleTask(
          botId,
          nextReq,
          step.prompt || step.title,
          model,
          nextDecision,
          ws,
          undefined,
          [],
          undefined,
          nextChain,
          lastSummary,
        );
      } catch (err) {
        await edit(botId, b => {
          line(b, "assistant", `任务链「${chain.name}」第 ${stepNum}/${chain.total} 步派发失败：${publicText(String(err)).slice(0, 180)}`);
        });
      }
      return;
    }
  } finally {
    chainAdvancing.delete(lockKey);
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
  const last = recent.get(id);
  if (last?.input === input && Date.now() - last.at < 2000) {
    // A newly confirmed profile can immediately complete the blocked request.
    // The durable request ID, revision and per-Bot lock still reject replays.
    const bot = bots().find(b => b.id === id);
    if (!bot?.lines.at(-1)?.configureWork || !(override || hasWorkTarget(bot))) return false;
  }
  busy.add(id);
  let request = "";
  try {
    // Keep the draft and all memory changes intact if the Host has no
    // usable lightweight scene. Native chat checks the selection again.
    const model = await invoke<string>("personal_bot_lightweight").catch(e => { throw Error(String(e)); });
    if (!model || !localBots()) throw Error("请检查目标机「设置 → 场景模型 → 轻量化」");
    const existingBot = bots().find(b => b.id === id);
    const ws = existingBot ? await gatherWorkspaceContext(existingBot) : {};
    const snapshot = await edit(id, bot => {
      if (bot.lines.some(l => l.id === requestId)) return false;
      if (revision !== undefined) checkRevision(bot, revision);
      if (bot.pending) return false;
      const hasWs = !!(ws.sessions?.length || ws.projects?.length || ws.availableModels?.length || ws.terminalMenus?.length || ws.defaultProfile);
      request = appendInput(bot, input, requestId, replyTo || hasWs ? { replyTo, workspace: hasWs ? ws : undefined } : undefined);
    });
    if (!snapshot) return false;
    // The request ID is durable now. A lost viewer ACK never restarts the model.
    accepted?.(true);
    recent.set(id, { input, at: Date.now() });
    if (snapshot.pending !== request) return true;
    if (!localBots()) throw Error("请返回本机");

    const previous = selectedTask(snapshot);
    let messages: Packet[] = [...snapshot.context];
    let decision: Decision = snapshot.lines.at(-1)?.preference
      ? { action: "chat", reply: "已更新私人记忆。", title: "" }
      : { action: "chat", reply: "", title: "" };

    if (!snapshot.lines.at(-1)?.preference) {
      for (let hop = 0; hop < 3; hop++) {
        if (!localBots()) throw Error("请返回本机");
        const raw = await invoke<string>("personal_bot_chat", { botId: id, model, messages });
        decision = decide(raw, input, previous, replyTo);
        if (decision.action === "inspect") {
          const inspectReq = decision;
          let inspected: unknown = null;
          if (inspectReq.threadId) {
            const targetId = inspectReq.threadId;
            inspected = await invoke("bot_inspect_session", { threadId: targetId, maxItems: 14 })
              .catch(() => {
                const t = state.threads.find(x => x.id === targetId);
                return t ? { id: t.id, title: t.title, cwd: t.cwd, model: t.model, running: t.running } : { error: "找不到指定会话" };
              });
          } else {
            inspected = await invoke("bot_list_sessions", { query: inspectReq.query, limit: 20 })
              .catch(() => ({ sessions: ws.sessions ?? [], projects: ws.projects ?? [] }));
          }
          messages = [
            ...messages,
            { role: "assistant", content: JSON.stringify(inspectReq) },
            { role: "user", content: JSON.stringify({ inspected, input }) },
          ];
          continue;
        }
        if (decision.action === "direct") {
          let directResult: QuickExecResult;
          try {
            directResult = await runQuickExec(decision.cwd, decision.command);
          } catch (err) {
            const msg = publicText(String(err)).slice(0, 240);
            decision = { action: "chat", reply: `${decision.title} 未完成：${msg}`, title: "" };
            break;
          }
          const summaryMessages: Packet[] = [
            ...messages,
            { role: "assistant", content: JSON.stringify(decision) },
            { role: "user", content: JSON.stringify({ directResult, input }) },
          ];
          const followRaw = await invoke<string>("personal_bot_chat", { botId: id, model, messages: summaryMessages }).catch(() => "");
          const follow = followRaw ? decide(followRaw, input, previous, replyTo) : null;
          if (follow && follow.action === "chat" && follow.reply) {
            decision = follow;
          } else {
            decision = { action: "chat", reply: formatQuickExecFallback(decision.title, directResult), title: "" };
          }
          break;
        }
        break;
      }
      if (decision.action === "inspect") {
        decision = { action: "chat", reply: "已查阅相关会话，请告诉我接下来希望如何处理。", title: "" };
      }
    }

    if (decision.action === "chat") {
      await edit(id, bot => {
        if (bot.pending !== request) return false;
        delete bot.pending;
        line(bot, "assistant", decision.reply);
        const lastLine = bot.lines[bot.lines.length - 1];
        lastLine.chatModel = model;
        if (decision.form) lastLine.askForm = decision.form;
        bot.context.push({ role: "assistant", content: decision.reply });
      });
      return true;
    }

    if (decision.action === "chain") {
      const chainId = uuid();
      const total = decision.steps.length;
      const remaining = [...decision.steps];
      let stepNum = 0;
      let prevResult = "";
      while (remaining.length > 0 && localBots()) {
        const step = remaining.shift()!;
        stepNum += 1;
        if (step.action === "direct") {
          try {
            const res = await runQuickExec(step.cwd!, step.command!);
            const summary = formatQuickExecFallback(`任务链「${decision.title}」第 ${stepNum}/${total} 步 · ${step.title}`, res);
            prevResult = summary;
            await edit(id, bot => {
              if (bot.pending === request) delete bot.pending;
              line(bot, "assistant", summary);
              const lastLine = bot.lines[bot.lines.length - 1];
              lastLine.chatModel = model;
              bot.context.push({ role: "assistant", content: summary });
            });
            if (!res.ok) {
              if (remaining.length) {
                await edit(id, bot => {
                  line(bot, "assistant", `任务链「${decision.title}」在第 ${stepNum}/${total} 步失败，后续 ${remaining.length} 步已停止。`);
                });
              }
              return true;
            }
            continue;
          } catch (err) {
            await edit(id, bot => {
              if (bot.pending === request) delete bot.pending;
              line(bot, "assistant", `任务链「${decision.title}」第 ${stepNum}/${total} 步执行失败：${publicText(String(err)).slice(0, 180)}`);
            });
            return true;
          }
        }
        const chain: TaskChain = { id: chainId, name: decision.title, step: stepNum, total, next: remaining };
        const stepReq = stepNum === 1 ? request : uuid();
        const stepDecision: Extract<Decision, { action: "start" | "continue" }> = step.action === "continue"
          ? {
              action: "continue",
              reply: "",
              title: step.title,
              threadId: step.threadId || previous?.id || "",
              prompt: step.prompt || step.title,
            }
          : {
              action: "start",
              reply: "",
              title: step.title,
              cwd: step.cwd,
              model: step.model,
              agentKind: step.agentKind,
              terminalMenuId: step.terminalMenuId,
              prompt: step.prompt || step.title,
            };
        return dispatchSingleTask(id, stepReq, step.prompt || input, model, stepDecision, ws, override, images, replyTo, chain, prevResult);
      }
      return true;
    }

    return dispatchSingleTask(id, request, input, model, decision, ws, override, images, replyTo);
  } catch (error) {
    if (!request) throw error;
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

async function cancelLocal(id: string, taskId: string, revision?: number) {
  const original = bots().find(b => b.id === id)?.tasks.find(t => t.id === taskId);
  if (!original || !["running", "waiting"].includes(original.phase)) return;
  const found = await status(id, taskId, original.after);
  if (!found) throw Error("无法确认原工作会话，未取消。");
  const saved = await edit(id, b => {
    if (revision !== undefined) checkRevision(b, revision);
    const t = b.tasks.find(t => t.id === taskId);
    if (!t || !localBots() || t.request !== original.request || t.after !== original.after || t.phase !== original.phase) return false;
    if (t.chain?.next?.length) t.chain.next = [];
    if (found.report) return applyReport(b, t, found.report);
    if (t.phase === "waiting") finish(b, t, "cancelled", "已停止等待，未继续执行。");
    else { t.phase = "cancelling"; t.started = Date.now(); }
  });
  if (saved?.tasks.find(t => t.id === taskId)?.phase === "cancelling" && localBots()) {
    try {
      if (found.attention === "已排队" || found.attention === "队列发送失败") {
        if (!(original.terminal ? removeTerminalQueuedPrompt(original.request) : removeQueuedPrompt(original.request))) {
          throw Error("队列已变化，请在工作会话中核对。");
        }
        await edit(id, b => {
          const task = b.tasks.find(t => t.request === original.request);
          if (task?.phase === "cancelling") finish(b, task, "cancelled", "已从会话队列移除。");
        });
      } else if (found.terminal) {
        const tab = getTerminalGroup("thread:" + taskId).tabs()[0];
        if (!tab || !sendTerminalCancel(tab)) throw Error("终端未就绪，请打开原会话核对。");
        holdTerminalPromptQueue(taskId);
      } else await api.cancelTurn(taskId);
    }
    catch (e) {
      await edit(id, b => {
        const t = b.tasks.find(t => t.id === taskId);
        if (t?.phase === "cancelling") t.phase = "running";
      });
      throw e;
    }
  }
}

// Called only after the native one-shot claim, never from event contents.
async function serve(a: Action) {
  if (!localBots()) throw Error(stale);
  if (a.kind === "index") return botIndex(bots());
  if (a.kind === "read") {
    const result = snapshot(bots(), a.id, a.revision);
    const owner = bots().find(b => b.id === (result.bot?.id ?? a.id));
    // Reconnect may miss the original permission event. Only advertise the
    // linked thread, never poll tool arguments or answer a permission here.
    const waiting = state.permissions.filter(p => owner?.tasks.some(t => t.id === p.threadId && active(t)));
    return { ...result, waiting: waiting.map(p => p.threadId) };
  }
  if (a.kind === "create") return createLocal(a.name, a.request);
  if (a.kind === "save") {
    if (!a.id) throw Error("请更新目标机并另开网页，再创建 Bot");
    return saveLocal(a.settings, a.id, a.revision);
  }
  const b = bots().find(b => b.id === a.id);
  if (!b) throw Error(stale);
  if (a.kind === "approval") {
    if (!b.tasks.some(t => t.id === a.task && t.linked && active(t))) return [];
    return state.permissions.filter(p => p.threadId === a.task);
  }
  if (a.kind === "send" && b.lines.some(l => l.id === a.request && l.role === "user")) return true;
  checkRevision(b, a.revision);
  switch (a.kind) {
    case "history": case "tasks": return earlier(b, a.kind, a.before);
    case "memory": return memoryPage(b, a.search, a.offset);
    case "remove": return removeLocal(a.id, a.revision);
    case "cancel": return cancelLocal(a.id, a.task, a.revision);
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

export function cancel(id: string, task: string) {
  return localBots() ? cancelLocal(id, task) : remote({kind: "cancel", id, revision: revisionOf(id), task});
}

// Only rehydrate a missed event when the user opens that specific work
// session. The normal permission card and native single-use resolver own it.
const restoredKeys = new Set<string>();
export function clearRestoredApprovals() {
  if (!restoredKeys.size) return;
  const keys = new Set(restoredKeys);
  restoredKeys.clear();
  setState(s => { s.permissions = s.permissions.filter(p => !keys.has(p.requestKey)); });
}

export async function restoreApproval(id: string, task: string) {
  if (localBots() || state.permissions.some(p => p.threadId === task)) return;
  const pending = await ask<PermissionRequest[]>({kind: "approval", id, task});
  setState(s => {
    for (const p of pending) {
      if (p.threadId === task && !s.permissions.some(q => q.requestKey === p.requestKey)) {
        restoredKeys.add(p.requestKey);
        s.permissions.push(p);
      }
    }
  });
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
  return () => { disposed = true; clearTimeout(timer); pauseViewer(); };
}

const manualNotice = "命令终端已创建。请打开工作会话检查草稿后手动发送，终端不提供结构化结果。";
const watched = (task: Task) => active(task) || task.phase === "waiting";

async function reconcile(id: string, snapshot: Task) {
  if ((snapshot.terminal === "command" && snapshot.phase === "waiting") || !watched(snapshot) || (busy.has(id) && snapshot.phase === "starting")) return;
  const found = await status(id, snapshot.id, snapshot.after);
  const grace = Date.now() - snapshot.started < (found?.worktree || found?.roaming || found?.terminal ? 90000 : 12000);
  const changed = found?.running && (snapshot.phase === "starting" || snapshot.phase === "waiting" || found.confirmed !== snapshot.confirmed || snapshot.attention !== found.attention);
  if (found?.terminal !== "command" && !found?.report && !changed && (found?.running || grace || (found && snapshot.phase === "waiting"))) return;
  let completedForChain: Task | undefined;
  await edit(id, bot => {
    const task = bot.tasks.find(t => t.id === snapshot.id);
    if (!task || task.request !== snapshot.request || task.after !== snapshot.after || !watched(task)) return false;
    if (found) { task.linked = true; task.confirmed = found.confirmed; task.attention = found.attention; }
    if (found?.terminal === "command") finish(bot, task, "waiting", manualNotice);
    else if (found?.report) {
      applyReport(bot, task, found.report);
      const nextPhase = task.phase as Task["phase"];
      if (task.chain?.next?.length) {
        if (nextPhase === "done") completedForChain = structuredClone(task);
        else if (nextPhase === "failed" || nextPhase === "cancelled" || nextPhase === "interrupted") {
          handleChainHalt(bot, task);
        }
      }
    } else if (found?.running) { if (task.phase !== "cancelling") task.phase = "running"; }
    else if (!grace) {
      finish(bot, task, "interrupted", "未找到运行中的轮次或完成记录。请核对工作会话，未自动重发。");
      if (task.chain?.next?.length) handleChainHalt(bot, task);
    } else return false;
  });
  if (completedForChain) void advanceChain(id, completedForChain);
}

// Observe even when the panel is closed. The native turn ledger survives lost
// events, reloads and app restarts. Never re-dispatch a pending request here.
export function watchBots() {
  let disposed = false;
  let off: (() => void) | undefined;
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
  void open().then(db => {
    const request = db.transaction("bots").objectStore("bots").getAll();
    request.onerror = () => notifyError(request.error);
    request.onsuccess = async () => {
      if (disposed) return;
      for (const bot of request.result) prepareBook(bot);
      setBots(request.result);
      if (panel() && !botId()) {
        const first = request.result[0]?.id ?? "";
        setBotId(first);
        if (first && !openBotIds().length) setOpenBotIds([first]);
      }
      for (const bot of bots()) {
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
      if (disposed) { off?.(); return; }
      void poll();
    };
  }).catch(notifyError);
  return () => { disposed = true; off?.(); clearTimeout(timer); setBots([]); setOpenBotIds([]); setCreatingPane(false); recent.clear(); creating.clear(); };
}
