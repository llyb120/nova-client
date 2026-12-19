import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { createSignal } from "solid-js";
import { newBrowserUuid as uuid } from "../browserUuid";
import { changeBot, checkRevision, earlier, memoryPage, snapshot, stale, type Action, type Change, type View } from "./exchange";
import { ask, clearViewer, detail, drafts, entries, refresh, remoteSession } from "./viewer";
import { expire, prepareBook } from "./memory";
import { api } from "../ipc";
import { isStarlinkActive } from "../starlink/bridge";
import { isTauriRuntime } from "../starlink/env";
import { showToast, state, setState, sendPromptTo } from "../store";
import { startNewSession, terminalMenu, type SessionProfile } from "../newSession";
import { enqueuePrompt, failedQueueIds, queuedPrompts, removeQueuedPrompt, releasePromptQueue } from "../promptQueue";
import { enqueueTerminalPrompt, terminalQueueFailedIds, terminalQueuedPrompts, removeTerminalQueuedPrompt, holdTerminalPromptQueue } from "../terminalPromptQueue";
import { getTerminalGroup, sendTerminalCancel } from "../terminalSessions";
import type { PromptImage, PermissionRequest } from "../types";
import { projectTerminal } from "./terminalStatus";
import {
  active, appendInput, applyReport, decide, finish, hasWorkTarget, line, newBot, publicText, selectedTask,
  sensitive, workInput, type Bot, type BotSettings, type Task, type WorkStatus,
} from "./conversation";

export const localBots = () => isTauriRuntime() && !isStarlinkActive();
export const [bots, setBots] = createSignal<Bot[]>([]);
export const [panel, setPanel] = createSignal(false);
export const [botId, setBotId] = createSignal("");
export const [collapsed, setCollapsed] = createSignal(false);
export const available = () => localBots() || !!remoteSession();
export const directory = () => localBots() ? bots() : entries();
export const current = (): View | undefined => localBots() ? bots().find(b => b.id === botId())
  : remoteSession() && detail()?.id === botId() ? detail() : undefined;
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
  const switching = panel() && id !== botId();
  setBotId(id || (localBots() ? bots()[0]?.id : "") || "");
  setPanel(true);
  setCollapsed(false);
  if (switching && remoteSession()) void sync(id);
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
  if (botId() === id) setBotId(bots()[0]?.id ?? "");
}

export function sessionProfile(bot: BotSettings): SessionProfile {
  return bot.profile ?? {
    cwd: bot.cwd ?? "", freshScratch: !bot.cwd, roam: null, terminalMenuId: undefined,
    quote: "", agentKind: bot.worker?.agentKind ?? "lyra", model: bot.worker?.model ?? "",
    mode: state.settings?.defaultMode ?? "build", reasoningEffort: bot.worker?.reasoningEffort ?? "",
  };
}

async function status(botId: string, threadId: string, after: number) {
  if (!localBots()) throw Error("Bot 仅可在本机使用");
  const bot = bots().find(b => b.id === botId);
  const task = bot?.tasks.find(t => t.id === threadId);
  const input = bot?.lines.find(l => l.id === task?.request && l.role === "user")?.text;
  const expected = input && workInput(input);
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

async function sendLocal(id: string, text: string, override?: SessionProfile, requestId = uuid(), images: PromptImage[] = [],
  revision?: number, accepted?: (value: boolean) => void) {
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
    const snapshot = await edit(id, bot => {
      if (bot.lines.some(l => l.id === requestId)) return false;
      if (revision !== undefined) checkRevision(bot, revision);
      if (bot.pending) return false;
      request = appendInput(bot, input, requestId);
    });
    if (!snapshot) return false;
    // The request ID is durable now. A lost viewer ACK never restarts the model.
    accepted?.(true);
    recent.set(id, { input, at: Date.now() });
    if (snapshot.pending !== request) return true;
    if (!localBots()) throw Error("请返回本机");
    const raw = await invoke<string>("personal_bot_chat", { botId: id, model, messages: snapshot.context });
    const previous = selectedTask(snapshot);
    const decision = snapshot.lines.at(-1)?.preference
      ? { action: "chat", reply: "已更新私人记忆。", title: "" } as const
      : decide(raw, input, previous);
    const continuing = decision.action === "continue" && previous;
    const before = continuing ? await status(id, continuing.id, continuing.after) : null;
    const profile = override ?? sessionProfile(snapshot);
    const preset = decision.action === "start" ? terminalMenu(profile.terminalMenuId) : undefined;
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
      if (decision.action === "chat") return respond(decision.reply);
      let task: Task;
      if (continuing) {
        const original = bot.tasks.find(t => t.id === continuing.id);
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
        if (original.approval || state.permissions.some(p => p.threadId === original.id)) return respond("请在原工作会话处理审批，Bot 不会代为确认。");
        task = original;
        task.after = before.cursor;
        task.target = { ...before.target, reasoningEffort: before.reasoningEffort };
        delete task.confirmed;
      } else {
        if (!hasWorkTarget({profile})) {
          return respond("尚未派发。请点「本次新建会话」确认目录和工作模型或终端，再核对消息并发送。也可以在「管理」里设置默认会话。", true);
        }
        task = {
          id: request, title: decision.title, target: { agentKind: profile.agentKind, model: preset ? preset.model || "" : profile.model,
            reasoningEffort: preset ? undefined : profile.reasoningEffort || undefined },
          terminal: preset ? preset.mode ?? "command" : undefined, menuId: preset?.id, sessionName: preset?.name, phase: "starting",
          request, linked: false, started: Date.now(), after: 0,
        };
        bot.tasks.push(task);
      }
      bot.selected = task.id;
      task.request = request;
      task.phase = "starting";
      task.started = Date.now();
      bot.context.push({ role: "assistant", content: JSON.stringify({ action: decision.action, title: task.title }) });
    });
    const task = saved?.tasks.find(t => t.request === request);
    if (!task) return true;
    if (!localBots()) throw Error("请返回本机");
    const text = workInput(input);
    if (continuing) {
      const claimed = await invoke<boolean>("claim_bot_input", { botId: id, threadId: task.id, requestId: request });
      if (!claimed) return true;
      if (!localBots()) throw Error("请返回本机");
      if (task.terminal) {
        enqueueTerminalPrompt(task.id, text, images, request);
      } else if (before?.running) {
        enqueuePrompt(task.id, text, images, request);
      } else {
        await sendPromptTo(task.id, text, images).finally(() => releasePromptQueue(task.id));
      }
    } else {
      const threadId = await startNewSession(profile, { text, images }, { botId: id, requestId: request });
      if (threadId !== task.id) throw Error("会话登记未确认，请查看工作区");
    }
    // A dispatch acknowledgement can precede the executor's running flag.
    // Keep "starting" until that flag (or an already completed turn) is visible.
    const receipt = localBots() ? await status(id, task.id, task.after).catch(() => null) : null;
    await edit(id, bot => {
      const work = bot.tasks.find(t => t.request === request);
      if (!work || work.phase !== "starting") return false;
      work.linked = true;
      work.confirmed = receipt?.confirmed;
      work.attention = receipt?.attention;
      if (work.terminal === "command") finish(bot, work, "waiting", manualNotice);
      else if (receipt?.report) applyReport(bot, work, receipt.report);
      else if (receipt?.running) work.phase = "running";
    });
    return true;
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
        void sendLocal(a.id, a.text, a.override, a.request, a.images, a.revision, resolve).then(resolve, reject);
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
  const b = current();
  if (!b || b.id !== id) throw Error(stale);
  return b.revision;
}

export async function sync(id = botId()) {
  if (!panel() || !remoteSession()) return;
  const next = await refresh(id);
  if (next !== undefined && panel() && remoteSession() && id === botId()) setBotId(next);
}

async function remote<T>(action: Action) {
  const session = remoteSession();
  try { return await ask<T>(action); }
  finally {
    if (session && session === remoteSession()) await sync();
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

export function send(id: string, text: string, override?: SessionProfile, request = uuid(), images: PromptImage[] = []) {
  return localBots() ? sendLocal(id, text, override, request, images)
    : remote<boolean>({kind: "send", id, revision: revisionOf(id), text, override, request, images});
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
  const poll = async () => {
    await sync();
    if (!disposed) timer = window.setTimeout(poll, document.hidden ? 8000 : 1800);
  };
  void poll();
  return () => { disposed = true; clearTimeout(timer); clearViewer(); };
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
    else if (!grace) finish(bot, task, "interrupted", "未找到运行中的轮次或完成记录。请核对工作会话，未自动重发。");
    else return false;
  });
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
      if (panel() && !botId()) setBotId(request.result[0]?.id ?? "");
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
  return () => { disposed = true; off?.(); clearTimeout(timer); setBots([]); recent.clear(); creating.clear(); };
}
