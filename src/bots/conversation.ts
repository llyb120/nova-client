import { newBrowserUuid as uuid } from "../browserUuid.ts";
import type { ModelTarget } from "../types";

export type WorkTarget = ModelTarget & { reasoningEffort?: string };
export type Role = "user" | "assistant";
export type Packet = { role: Role; content: string };
export type ChatLine = { id: string; role: Role; text: string; task?: string; preference?: boolean };
export type Memory = { key: string; value: string; source: string };
export const phases = {
  starting: "派发中", running: "执行中", waiting: "待补充", cancelling: "取消中",
  done: "完成", failed: "失败", cancelled: "已取消", interrupted: "已中断",
};
export type Task = {
  id: string; title: string; phase: keyof typeof phases; target: WorkTarget; confirmed?: string;
  request: string; after: number; started: number; linked: boolean; approval?: boolean;
};
export type BotSettings = {
  name: string; model: string; worker: WorkTarget; cwd: string; remember: boolean;
};
export type Bot = BotSettings & {
  id: string; revision: number; lines: ChatLine[]; memory: Memory[]; tasks: Task[];
  selected?: string; pending?: string; context: Packet[]; changes: string[];
};
export type WorkStatus = {
  running: boolean; cursor: number; target: WorkTarget; reasoningEffort?: string; confirmed?: string;
  report: { id: number; reason: string; answer: string } | null;
};

export function newBot(settings: BotSettings): Bot {
  return { ...settings, id: uuid(), revision: 0, lines: [], memory: [], tasks: [], context: [], changes: [] };
}

export function line(bot: Bot, role: Role, text: string, task?: string, id = uuid()) {
  const entry = { id, role, text, task };
  bot.lines.push(entry);
  return entry.id;
}

export const selectedTask = (bot: Bot) => bot.tasks.find(t => t.id === bot.selected);
export const active = (task: Task) => ["starting", "running", "cancelling"].includes(task.phase);

const secret = /-----BEGIN [^-]*PRIVATE KEY|\b(?:sk-|gh[pousr]_|github_pat_|AKIA|xox[baprs]-)[a-z0-9_-]{8,}|bearer\s+\S+|(?:api[_ -]?key|password|token|secret|密码|密钥|令牌)\s*(?:[:=：]|是|为)\s*\S+|:\/\/[^\s/]+:[^\s/]+@|\beyJ[\w-]+\.[\w-]+\.[\w-]+/i;
export const sensitive = (text: string) => secret.test(text);
export function publicText(text: string) {
  const clean = text.replace(/<(think|thinking|reasoning)\b[^>]*>[\s\S]*?(?:<\/\1>|$)/gi, "").trim();
  return sensitive(clean) ? "内容可能包含密钥，已隐藏。" : clean;
}

export function remember(bot: Bot, key: string, value: string, source: string) {
  key = key.trim();
  value = value.trim();
  if (!key || !value || key.length > 32 || value.length > 180 || sensitive(key + "：" + value)) {
    throw Error("请填写简短、不含密钥的记忆（主题 32 字，内容 180 字以内）");
  }
  const previous = bot.memory.find(m => m.key === key);
  if (previous) {
    previous.value = value;
    previous.source = source;
    bot.changes.push(key);
  } else bot.memory.push({ key, value, source });
}

export function forget(bot: Bot, key: string) {
  bot.memory = bot.memory.filter(m => m.key !== key);
  bot.changes.push(key);
}

// Only the user's own, explicit stable preferences qualify. Never mine a worker,
// assistant, code block, question, one-off instruction, or inferred identity.
function learn(bot: Bot, input: string, source: string) {
  if (!bot.remember || /[\n?？`]|这次|本次|暂时|不要记|别记/.test(input) || sensitive(input)) return;
  const match = input.match(/^(?:请)?(?:记住[：:,， ]*)?(?:以后|今后|长期|始终)?(?:请)?(叫我|称呼我为|我偏好|我喜欢用|用.{1,16}回复我)(.{0,100}?)?[。.!！]?$/);
  if (!match) return;
  const [, kind, detail = ""] = match;
  const language = kind.startsWith("用");
  const key = language ? "回复语言" : kind.startsWith("我") ? "偏好" : "称呼";
  const value = language ? kind.slice(1, -3) : detail.trim();
  if (!value || (language && detail) || sensitive(key + "：" + value)) return;
  if (/[，,。；;！!]|帮我|请执行|请实现|然后|再把/.test(value) || (key === "称呼" && value.length > 24)) return;
  remember(bot, key, value, source);
  bot.lines[bot.lines.length - 1].preference = true;
}

// Persist the exact user packet before the HTTP call. A correction is a new
// tail delta. A compaction starts a new context, leaving the transcript intact.
export function appendInput(bot: Bot, input: string, requestId = uuid()) {
  const source = line(bot, "user", input, undefined, requestId);
  learn(bot, input, source);
  const selected = selectedTask(bot);
  const size = bot.context.reduce((sum, m) => sum + m.content.length, 0);
  let recap: string[] | undefined;
  if (size + input.length > 48000 || bot.context.length >= 128) {
    // Omit superseded preferences and their echoed acknowledgements. Current
    // values are supplied afresh, and the full local transcript stays intact.
    const recent = bot.lines.slice(-25, -1);
    recap = recent.filter((l, i) => !l.preference && !(l.role === "assistant" && recent[i - 1]?.preference))
      .map(l => l.role + " " + l.text.slice(0, 160));
    bot.context = [];
  }
  const memory = bot.memory.filter(m =>
    ["称呼", "回复语言", "偏好"].includes(m.key) || input.includes(m.key) || /记忆|记得|偏好/.test(input)
  ).slice(-8).map(({ key, value }) => ({ key, value }));
  const corrections = [...new Set(bot.changes)].map(key => ({
    key, value: bot.memory.find(m => m.key === key)?.value ?? null,
  }));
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
  bot.changes = [];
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
    /^(?:为什么|怎么理解|如何理解|这是什么|有什么区别|能否解释|what is |why |how does )|先(?:只)?(?:讨论|聊|分析|解释|说说|看看|规划)|只(?:想|要|是)?(?:讨论|问|聊|解释|分析|看看)|(?:别|不要|不用|暂不|不必|无需|先不)(?:真的|实际|开始|去|马上|立刻|再)?(?:做|动|执行|实现|实施|修改|改|运行|派发|操作|写)|(?:do not|don't|don’t|no need to)\s+(?:run|do|implement|execute|change|write)|discuss only/i.test(input)) {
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
  task.phase = phase;
  line(bot, "assistant", task.title + " · " + phases[phase] + "\n" + text, task.id);
}

export function applyReport(bot: Bot, task: Task, report: NonNullable<WorkStatus["report"]>) {
  if (report.id <= task.after) return;
  task.after = report.id;
  const text = publicText(report.answer);
  const requested = task.target.model.match(/\/variant\/(minimal|low|medium|high|xhigh|max|ultra)$/)?.[1];
  if (requested && task.confirmed && !task.confirmed.endsWith("/variant/" + requested)) {
    finish(bot, task, "failed", "执行器确认的推理档与请求不符，请核对工作会话。未自动重试。");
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
