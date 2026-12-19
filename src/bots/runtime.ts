import { invoke } from "@tauri-apps/api/core";
import { createSignal } from "solid-js";
import { newBrowserUuid as uuid } from "../browserUuid";
import { expire, prepareBook } from "./memory";
import { api } from "../ipc";
import { isStarlinkActive } from "../starlink/bridge";
import { isTauriRuntime } from "../starlink/env";
import { showToast, state, sendPromptTo } from "../store";
import { startNewSession, terminalMenu, type SessionProfile } from "../newSession";
import { enqueuePrompt, failedQueueIds, queuedPrompts, removeQueuedPrompt, releasePromptQueue } from "../promptQueue";
import { enqueueTerminalPrompt, terminalQueueFailedIds, terminalQueuedPrompts, removeTerminalQueuedPrompt, holdTerminalPromptQueue } from "../terminalPromptQueue";
import { getTerminalGroup, sendTerminalCancel } from "../terminalSessions";
import type { PromptImage } from "../types";
import { projectTerminal } from "./terminalStatus";
import {
  active, appendInput, applyReport, decide, finish, line, newBot, publicText, selectedTask,
  sensitive, workInput, type Bot, type BotSettings, type Task, type WorkStatus,
} from "./conversation";

export const localBots = () => isTauriRuntime() && !isStarlinkActive();
export const [bots, setBots] = createSignal<Bot[]>([]);
export const [panel, setPanel] = createSignal(false);
export const [botId, setBotId] = createSignal("");
export const [collapsed, setCollapsed] = createSignal(false);
export const current = () => bots().find(b => b.id === botId());
export const notifyError = (e: unknown) => showToast(String(e));

let database: Promise<IDBDatabase> | undefined;
function open() {
  return database ??= new Promise((resolve, reject) => {
    const request = indexedDB.open("nova-personal-bots", 1);
    request.onupgradeneeded = () => request.result.createObjectStore("bots", { keyPath: "id" });
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

// Each read/modify/write is one transaction against a single Bot ID. The model
// and worker run outside the transaction, guarded by the committed request ID.
export async function edit(id: string, change: (bot: Bot) => void | false, create?: Bot, remove = false) {
  const db = await open();
  return new Promise<Bot | null>((resolve, reject) => {
    const tx = db.transaction("bots", "readwrite");
    const store = tx.objectStore("bots");
    const request = store.get(id);
    let saved: Bot | null = null;
    request.onsuccess = () => {
      try {
        if (create && request.result) throw Error("Bot 已存在");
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
      if (saved) setBots(list => {
        const rest = list.filter(b => b.id !== id);
        if (remove) return rest;
        return rest.length === list.length ? [...list, saved!] : list.map(b => b.id === id ? saved! : b);
      });
      resolve(saved);
    };
  });
}

export function select(id: string) {
  setBotId(id);
  setPanel(true);
  setCollapsed(false);
}

export async function saveBot(settings: BotSettings, id?: string) {
  if (!settings.name.trim() || !settings.model || (!settings.profile?.model && settings.profile?.terminalMenuId === undefined)) throw Error("请填写名称并选择对话模型和工作会话");
  const bot = id ? undefined : newBot(settings);
  const saved = await edit(id ?? bot!.id, b => { Object.assign(b, settings); delete b.worker; delete b.cwd; }, bot);
  if (saved) select(saved.id);
}

export async function removeBot(id: string) {
  await edit(id, bot => {
    if (bot.pending || bot.tasks.some(active)) throw Error("请先停止进行中的工作");
  }, undefined, true);
  localStorage.removeItem("nova.bot.draft." + id);
  localStorage.removeItem("nova.bot.request." + id);
  recent.delete(id);
  if (botId() === id) select(bots()[0]?.id ?? "");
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

export async function send(id: string, text: string, override?: SessionProfile, requestId = uuid(), images: PromptImage[] = []) {
  const input = text.trim();
  if (!input || busy.has(id) || !localBots()) return false;
  if (sensitive(input) || publicText(input) !== input) throw Error("请移除密钥或私有推理后再发送");
  const last = recent.get(id);
  if (last?.input === input && Date.now() - last.at < 2000) return false;
  busy.add(id);
  let request = "";
  try {
    const snapshot = await edit(id, bot => {
      if (bot.pending || bot.lines.some(l => l.id === requestId)) return false;
      request = appendInput(bot, input, requestId);
    });
    if (!snapshot) return false;
    recent.set(id, { input, at: Date.now() });
    if (snapshot.pending !== request) return true;
    if (!localBots()) throw Error("请返回本机");
    const raw = await invoke<string>("personal_bot_chat", { botId: id, model: snapshot.model, messages: snapshot.context });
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
      const respond = (answer: string) => {
        line(bot, "assistant", answer);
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

export async function cancel(id: string, taskId: string) {
  const original = bots().find(b => b.id === id)?.tasks.find(t => t.id === taskId);
  if (!original || !["running", "waiting"].includes(original.phase)) return;
  const found = await status(id, taskId, original.after);
  if (!found) throw Error("无法确认原工作会话，未取消。");
  const saved = await edit(id, b => {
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
      void poll();
    };
  }).catch(notifyError);
  return () => { disposed = true; clearTimeout(timer); };
}
