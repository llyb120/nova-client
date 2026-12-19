import { newBrowserUuid as uuid } from "../browserUuid.ts";
import type { SessionProfile } from "../newSession";
import type { TerminalMenuMode, ModelTarget } from "../types";
import { capture, expire, recall, takeChanges, type MemoryBook } from "./memory.ts";
import { sensitive, publicText } from "./privacy.ts";
export { sensitive, publicText } from "./privacy.ts";
export { remember, forget } from "./memory.ts";

export type WorkTarget = ModelTarget & { reasoningEffort?: string };
export type Role = "user" | "assistant";
export type Packet = { role: Role; content: string };
export type ChatLine = { id: string; role: Role; text: string; task?: string; chatModel?: string; configureWork?: boolean; preference?: boolean; privateContext?: boolean };

export const phases = {
  starting: "派发中", running: "执行中", waiting: "待补充", cancelling: "取消中",
  done: "完成", failed: "失败", cancelled: "已取消", interrupted: "已中断",
};
export type Task = {
  id: string; title: string; phase: keyof typeof phases; target: WorkTarget; confirmed?: string;
  terminal?: TerminalMenuMode; menuId?: string; sessionName?: string; attention?: string;
  request: string; after: number; started: number; linked: boolean; approval?: boolean;
};
export type BotSettings = {
  profile?: SessionProfile;
  name: string; remember: boolean;
  /** Historical chat selection only. Never send it to the provider. */
  model?: string;
  /** Read legacy Bot settings on upgrade. New profiles use the Home composer. */
  worker?: WorkTarget; cwd?: string;
};
export type Bot = BotSettings & MemoryBook & {
  id: string; revision: number; lines: ChatLine[]; tasks: Task[];
  selected?: string; pending?: string; context: Packet[];
};
export type WorkStatus = {
  running: boolean; cursor: number; target: WorkTarget; reasoningEffort?: string; confirmed?: string;
  terminal?: TerminalMenuMode; attention?: string; roaming?: boolean; worktree?: boolean;
  report: { id: number; reason: string; answer: string } | null;
};

export function newBot(settings: BotSettings, id = uuid()): Bot {
  return { ...settings, id, revision: 0, lines: [], memory: [], memoryVersion: 0, removed: {}, tasks: [], context: [], changes: [] };
}

export function hasWorkTarget(bot: Pick<BotSettings, "profile" | "worker">) {
  return bot.profile ? !!(bot.profile.terminalMenuId || bot.profile.model?.trim()) : !!bot.worker?.model?.trim();
}

export function line(bot: Bot, role: Role, text: string, task?: string, id = uuid()) {
  const entry = { id, role, text, task };
  bot.lines.push(entry);
  return entry.id;
}

export const selectedTask = (bot: Pick<Bot, "tasks" | "selected">) => bot.tasks.find(t => t.id === bot.selected);
export const active = (task: Task) => ["starting", "running", "cancelling"].includes(task.phase);

// Persist the exact user packet before the HTTP call. A correction is a new
// tail delta. A compaction starts a new context, leaving the transcript intact.
export function appendInput(bot: Bot, input: string, requestId = uuid()) {
  if (bot.lines.some(l => l.id === requestId)) throw Error("此消息已处理");
  expire(bot);
  const source = line(bot, "user", input, undefined, requestId);
  const captured = capture(bot, input, source);
  if (captured.local || captured.learned) bot.lines[bot.lines.length - 1].preference = true;
  if (captured.local) {
    // Local management does not call a provider, append a worker goal, or
    // consume the correction waiting for the next conversational packet.
    line(bot, "assistant", captured.local);
    return source;
  }
  const selected = selectedTask(bot);
  const size = bot.context.reduce((sum, m) => sum + m.content.length, 0);
  let recap: string[] | undefined;
  if (size + input.length > 48000 || bot.context.length >= 128 || bot.changes.length > 8) {
    // Omit superseded preferences and their echoed acknowledgements. Current
    // values are supplied afresh, and the full local transcript stays intact.
    const recent = bot.lines.slice(-25, -1);
    recap = recent.filter((l, i) => !l.task && !l.preference &&
      !(l.role === "assistant" && (!i || recent[i - 1]?.preference || recent[i - 1]?.privateContext)))
      .map(l => l.role + " " + l.text.slice(0, 160));
    bot.context = [];
  }
  const memory = recall(bot, input, selected?.title);
  const corrections = takeChanges(bot, memory);
  if (memory.length || corrections.length) bot.lines[bot.lines.length - 1].privateContext = true;
  const results: string[] = [];
  for (let i = bot.lines.length - 2; i >= 0 && results.length < 6; i--) {
    const update = bot.lines[i];
    if (update.role === "user") break;
    if (update.task) results.unshift(update.text);
  }
  bot.context.push({ role: "user", content: JSON.stringify({
    recap, selected: selected && { title: selected.title, status: phases[selected.phase] },
    memory, corrections, results, input,
  }) });
  bot.pending = source;
  return source;
}

type Decision = { action: "chat" | "start" | "continue"; reply: string; title: string };
export function decide(raw: string, input: string, selected?: Task): Decision {
  const chat = (reply: string): Decision => ({ action: "chat", reply, title: "" });
  let output;
  const text = publicText(raw).replace(/^\x60{3}(?:json)?\s*|\s*\x60{3}$/gi, "");
  try { output = JSON.parse(text); } catch { return chat(text || "请重新描述需求。"); }
  const reply = typeof output?.reply === "string" ? publicText(output.reply) : "";
  if (!["continue", "start"].includes(output?.action)) return chat(reply || "请说明想讨论或交付的内容。");
  const discussion = /^(?:请|帮我|能否|可以)?(?:解释|对比|比较|讲讲|聊聊|说说|讨论|聊一下|explain\b|compare\b)/i.test(input) &&
    !/(?:并且?|然后|接着|之后|再|请|[，,])\s*(?:交付|实施|生成|写入|执行|实现|提交|导出|制作)|(?:and|then) (?:implement|deliver)\b/i.test(input);
  if (discussion || /^(?:你好|嗨|hi|hello|谢谢|早上好|晚安)[！!.。~ ]*$/i.test(input) ||
    /(?:[吗呢么]|如何|怎么样|可行|合适)[？?。 ]*$/.test(input) ||
    /^(?:为什么|怎么|如何|这是什么|有什么区别|能否解释|what is |why |how does )|先(?:只)?(?:讨论|聊|分析|解释|说说|看看|规划)|只(?:想|要|是)?(?:讨论|问|聊|解释|分析|看看)|(?:别|不要|不用|暂不|不必|无需|先不)(?:真的|实际|开始|去|马上|立刻|再)?(?:做|动|执行|实现|实施|修改|改|运行|派发|操作|写)|(?:do not|don't|don’t|no need to)\s+(?:run|do|implement|execute|change|write)|discuss only/i.test(input)) {
    return chat("先只讨论，没有派发工作。");
  }
  const title = typeof output.title === "string" ? publicText(output.title).slice(0, 56) : "";
  const followUp = /^(?:请)?(?:补充|更正|纠正|改为|继续|接着|顺便|改成|追加|再把|刚才|上一(?:个|条)|还要|另外还要|也要|再加|上面|同一个|follow[- ]?up|continue\b)/i.test(input);
  if (output.action === "continue" || followUp || (selected && title === selected.title)) {
    if (!selected) return chat("请先选中要继续的工作。");
    return { action: "continue", reply: "", title: selected.title };
  }
  if (!title) return chat("请说明要交付的目标。");
  return { action: "start", reply: "", title };
}

// Never forward a model-generated brief, private preferences, conversation or
// slash command. Only this explicit user request goes to the selected workspace.
export function workInput(input: string) {
  if (sensitive(input) || publicText(input) !== input.trim()) throw Error("请移除密钥和私有推理后再发送");
  return "用户本次任务（仅按原授权执行，保留所有审批）：\n" + input +
    "\n\n请将日志留在此工作会话。需要用户补充时请仅回复「待补充：具体问题」。结束时用两行简述「结果：…」或「失败：…」和「验证：实际检查或未验证」，不含密钥或推理。";
}

export function finish(bot: Bot, task: Task, phase: Task["phase"], text: string) {
  delete task.attention;
  task.phase = phase;
  line(bot, "assistant", task.title + " · " + phases[phase] + "\n" + text, task.id);
}

export function applyReport(bot: Bot, task: Task, report: NonNullable<WorkStatus["report"]>) {
  if (report.id <= task.after) return;
  task.after = report.id;
  const text = publicText(report.answer);
  const requested = !task.terminal && task.target.model.match(/\/variant\/(minimal|low|medium|high|xhigh|max|ultra)$/)?.[1];
  if (requested && task.confirmed && !task.confirmed.endsWith("/variant/" + requested)) {
    finish(bot, task, "failed", "执行器确认的推理档与请求不符，请核对工作会话。未自动重试。");
    return;
  }
  if (task.terminal && task.target.model && task.confirmed && task.confirmed !== task.target.model && report.reason === "end_turn") {
    finish(bot, task, "failed", "终端回报的模型名与请求不一致，请打开工作会话核对型号或别名。未自动重试。");
    return;
  }
  const question = text.match(/^待补充[：:]\s*(.+)/s);
  task.approval = report.reason === "needs_confirmation";
  if (task.approval) {
    finish(bot, task, "waiting", "需要审批，请打开工作会话确认。");
  } else if (report.reason === "aborted") {
    finish(bot, task, "interrupted", "工作中断，未自动重试。验证未完成。");
  } else if (/^(cancelled|force_cancelled)$/.test(report.reason)) {
    finish(bot, task, "cancelled", "已停止。验证未完成。");
  } else if (report.reason === "end_turn" && question) {
    finish(bot, task, "waiting", question[1].slice(0, 360));
  } else {
    const failure = text.match(/^失败[：:][ \t]*(.+)/m)?.[1];
    const failed = report.reason !== "end_turn" || !text || !!failure;
    const unconfirmed = !task.confirmed && report.reason === "error";
    const result = failed
      ? failure ?? (unconfirmed ? "执行器未确认模型或推理档，请查看工作会话。" : "执行未正常结束，请查看工作会话。")
      : text.match(/^结果[：:][ \t]*(.+)/m)?.[1] ?? text.split("\n")[0];
    const verification = report.reason !== "end_turn" ? "未完成" : text.match(/^验证[：:][ \t]*(.+)/m)?.[1] ?? "未报告";
    finish(bot, task, failed ? "failed" : "done", result.slice(0, 420) + "\n验证：" + verification.slice(0, 180));
  }
}
