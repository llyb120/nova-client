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

export type ReplyTarget =
  | { kind: "message"; id: string; role: Role; snippet: string; task?: string }
  | { kind: "task"; id: string; title: string; phase?: keyof typeof phases };

export type AskFormOption = { label: string; value: string };
export type AskFormField = {
  id: string;
  label: string;
  kind: "select" | "text" | "radio" | "checkbox";
  required?: boolean;
  placeholder?: string;
  defaultValue?: string;
  options?: AskFormOption[];
};
export type AskForm = {
  title?: string;
  submitLabel?: string;
  fields: AskFormField[];
  submitted?: Record<string, string>;
};

export type ChainStep = {
  action: "start" | "continue" | "direct";
  title: string;
  prompt?: string;
  threadId?: string;
  cwd?: string;
  model?: string;
  agentKind?: string;
  terminalMenuId?: string;
  command?: string;
};

export type TaskChain = {
  id: string;
  name: string;
  step: number;
  total: number;
  next: ChainStep[];
};

export type WorkspaceSessionSummary = {
  id: string;
  title: string;
  cwd: string;
  agentKind: string;
  model: string;
  terminal?: string | null;
  running: boolean;
  updatedAt?: number;
  botOwned?: boolean;
  lastUser?: string;
  lastAssistant?: string;
};

export type WorkspaceContext = {
  sessions?: WorkspaceSessionSummary[];
  projects?: Array<{ path: string; name: string }>;
  availableModels?: Array<{ agentKind: string; model: string; name?: string }>;
  terminalMenus?: Array<{ id: string; name: string; mode?: string; model?: string }>;
  defaultProfile?: { cwd?: string; agentKind?: string; model?: string; terminalMenuId?: string };
};

export type ChatLine = {
  id: string;
  role: Role;
  text: string;
  task?: string;
  replyTo?: ReplyTarget;
  askForm?: AskForm;
  chatModel?: string;
  configureWork?: boolean;
  preference?: boolean;
  privateContext?: boolean;
};

export const phases = {
  starting: "派发中", running: "执行中", waiting: "待补充", cancelling: "取消中",
  done: "完成", failed: "失败", cancelled: "已取消", interrupted: "已中断",
};
export type Task = {
  id: string; title: string; phase: keyof typeof phases; target: WorkTarget; confirmed?: string;
  terminal?: TerminalMenuMode; menuId?: string; sessionName?: string; attention?: string;
  request: string; after: number; started: number; linked: boolean; approval?: boolean;
  adopted?: boolean; chain?: TaskChain; dispatchedText?: string;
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

export function line(bot: Bot, role: Role, text: string, task?: string, id = uuid(), replyTo?: ReplyTarget) {
  const entry: ChatLine = replyTo ? { id, role, text, task, replyTo } : { id, role, text, task };
  bot.lines.push(entry);
  return entry.id;
}

export const selectedTask = (bot: Pick<Bot, "tasks" | "selected">) => bot.tasks.find(t => t.id === bot.selected);
export const active = (task: Task) => ["starting", "running", "cancelling"].includes(task.phase);

// Persist the exact user packet before the HTTP call. A correction is a new
// tail delta. A compaction starts a new context, leaving the transcript intact.
export function appendInput(
  bot: Bot,
  input: string,
  requestId = uuid(),
  options?: { replyTo?: ReplyTarget; workspace?: WorkspaceContext },
) {
  if (bot.lines.some(l => l.id === requestId)) throw Error("此消息已处理");
  expire(bot);
  const replyTo = options?.replyTo;
  const source = line(bot, "user", input, undefined, requestId, replyTo);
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
  const payload: Record<string, unknown> = {
    recap,
    selected: selected && { id: selected.id, title: selected.title, status: phases[selected.phase] },
    memory,
    corrections,
    results,
    input,
  };
  if (replyTo) payload.replyTo = replyTo;
  const ws = options?.workspace;
  if (ws) {
    if (ws.sessions?.length) payload.sessions = ws.sessions;
    if (ws.projects?.length) payload.projects = ws.projects;
    if (ws.availableModels?.length) payload.availableModels = ws.availableModels;
    if (ws.terminalMenus?.length) payload.terminalMenus = ws.terminalMenus;
    if (ws.defaultProfile) payload.defaultProfile = ws.defaultProfile;
  }
  bot.context.push({ role: "user", content: JSON.stringify(payload) });
  bot.pending = source;
  return source;
}

export type Decision =
  | { action: "chat"; reply: string; title: string; form?: AskForm }
  | { action: "inspect"; reply: ""; title: ""; threadId?: string; query?: string }
  | { action: "direct"; reply: ""; title: string; cwd: string; command: string }
  | { action: "continue"; reply: ""; title: string; threadId: string; prompt?: string }
  | {
      action: "start";
      reply: "";
      title: string;
      cwd?: string;
      model?: string;
      agentKind?: string;
      terminalMenuId?: string;
      prompt?: string;
    }
  | { action: "chain"; reply: ""; title: string; steps: ChainStep[] };

const cleanStr = (v: unknown, max = 400): string | undefined => {
  if (typeof v !== "string") return undefined;
  const s = publicText(v).trim();
  return s ? s.slice(0, max) : undefined;
};

export function parseAskForm(raw: unknown): AskForm | undefined {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const obj = raw as Record<string, unknown>;
  if (!Array.isArray(obj.fields) || !obj.fields.length) return undefined;
  const fields: AskFormField[] = [];
  for (let i = 0; i < obj.fields.length && fields.length < 8; i++) {
    const item = obj.fields[i];
    if (!item || typeof item !== "object") continue;
    const f = item as Record<string, unknown>;
    const label = cleanStr(f.label, 80);
    if (!label) continue;
    const id = cleanStr(f.id, 48) || `field_${i + 1}`;
    const rawKind = typeof f.kind === "string" ? f.kind : "text";
    let kind: AskFormField["kind"] =
      rawKind === "select" || rawKind === "radio" || rawKind === "checkbox" || rawKind === "text"
        ? rawKind
        : "text";
    let options: AskFormOption[] | undefined;
    if (Array.isArray(f.options)) {
      options = [];
      for (const opt of f.options) {
        if (options.length >= 20) break;
        if (typeof opt === "string") {
          const val = cleanStr(opt, 160);
          if (val) options.push({ label: val, value: val });
        } else if (opt && typeof opt === "object") {
          const o = opt as Record<string, unknown>;
          const val = cleanStr(o.value, 240) || cleanStr(o.label, 240);
          const lbl = cleanStr(o.label, 120) || val;
          if (val && lbl) options.push({ label: lbl, value: val });
        }
      }
      if (!options.length) options = undefined;
    }
    if ((kind === "select" || kind === "radio" || kind === "checkbox") && !options?.length) {
      kind = "text";
    }
    fields.push({
      id,
      label,
      kind,
      required: typeof f.required === "boolean" ? f.required : undefined,
      placeholder: cleanStr(f.placeholder, 120),
      defaultValue: cleanStr(f.defaultValue, 240),
      options,
    });
  }
  if (!fields.length) return undefined;
  return {
    title: cleanStr(obj.title, 80),
    submitLabel: cleanStr(obj.submitLabel, 32),
    fields,
  };
}

function parseChainStep(raw: unknown): ChainStep | null {
  if (!raw || typeof raw !== "object") return null;
  const s = raw as Record<string, unknown>;
  const action = s.action === "direct" || s.action === "continue" || s.action === "start" ? s.action : null;
  if (!action) return null;
  const command = cleanStr(s.command, 600);
  const cwd = cleanStr(s.cwd, 500);
  const title = cleanStr(s.title, 56) || (action === "direct" && command ? command.slice(0, 40) : "");
  if (!title) return null;
  if (action === "direct" && (!cwd || !command)) return null;
  return {
    action,
    title,
    prompt: cleanStr(s.prompt, 2000),
    threadId: cleanStr(s.threadId, 128),
    cwd,
    model: cleanStr(s.model, 200),
    agentKind: cleanStr(s.agentKind, 32),
    terminalMenuId: cleanStr(s.terminalMenuId, 128),
    command,
  };
}

export function decide(raw: string, input: string, selected?: Task, replyTo?: ReplyTarget): Decision {
  const chat = (reply: string, form?: AskForm): Decision => (form ? { action: "chat", reply, title: "", form } : { action: "chat", reply, title: "" });
  let output: Record<string, unknown>;
  const text = publicText(raw).replace(/^\x60{3}(?:json)?\s*|\s*\x60{3}$/gi, "");
  try {
    const parsed = JSON.parse(text);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return chat(text || "请重新描述需求。");
    output = parsed as Record<string, unknown>;
  } catch {
    return chat(text || "请重新描述需求。");
  }
  const reply = typeof output.reply === "string" ? publicText(output.reply) : "";
  const form = parseAskForm(output.form);
  const action = output.action;

  // Read-only session inspection is always safe, even on question prompts.
  if (action === "inspect") {
    const threadId = cleanStr(output.threadId, 128);
    const query = cleanStr(output.query, 160);
    if (!threadId && !query) return chat(reply || "请说明要查询的会话或关键词。", form);
    return { action: "inspect", reply: "", title: "", threadId, query };
  }

  if (typeof action !== "string" || !["continue", "start", "direct", "chain"].includes(action)) {
    return chat(reply || (form ? "请确认以下信息：" : "请说明想讨论或交付的内容。"), form);
  }

  const discussion = /^(?:请|帮我|能否|可以)?(?:解释|对比|比较|讲讲|聊聊|说说|讨论|聊一下|explain\b|compare\b)/i.test(input) &&
    !/(?:并且?|然后|接着|之后|再|请|[，,])\s*(?:交付|实施|生成|写入|执行|实现|提交|导出|制作)|(?:and|then) (?:implement|deliver)\b/i.test(input);
  if (discussion || /^(?:你好|嗨|hi|hello|谢谢|早上好|晚安)[！!.。~ ]*$/i.test(input) ||
    /(?:[吗呢么]|如何|怎么样|可行|合适)[？?。 ]*$/.test(input) ||
    /^(?:为什么|怎么|如何|这是什么|有什么区别|能否解释|what is |why |how does )|先(?:只)?(?:讨论|聊|分析|解释|说说|看看|规划)|只(?:想|要|是)?(?:讨论|问|聊|解释|分析|看看)|(?:别|不要|不用|暂不|不必|无需|先不)(?:真的|实际|开始|去|马上|立刻|再)?(?:做|动|执行|实现|实施|修改|改|运行|派发|操作|写)|(?:do not|don't|don’t|no need to)\s+(?:run|do|implement|execute|change|write)|discuss only/i.test(input)) {
    return chat("先只讨论，没有派发工作。");
  }

  const title = cleanStr(output.title, 56) ?? "";
  const prompt = cleanStr(output.prompt, 2000);
  const cwd = cleanStr(output.cwd, 500);
  const model = cleanStr(output.model, 200);
  const agentKind = cleanStr(output.agentKind, 32);
  const terminalMenuId = cleanStr(output.terminalMenuId, 128);
  const explicitThreadId = cleanStr(output.threadId, 128);
  const replyTaskId = replyTo?.kind === "task" ? replyTo.id : replyTo?.task;

  if (action === "direct") {
    const command = cleanStr(output.command, 600);
    if (!cwd || !command) {
      return chat(reply || "缺少目标目录或执行命令，请确认项目路径后再试。", form);
    }
    return { action: "direct", reply: "", title: title || command.slice(0, 40), cwd, command };
  }

  if (action === "chain") {
    const rawSteps = Array.isArray(output.steps) ? output.steps : [];
    const steps = rawSteps.map(parseChainStep).filter((s): s is ChainStep => !!s).slice(0, 6);
    if (!steps.length) return chat(reply || "请明确任务链的执行步骤。", form);
    if (steps.length === 1) {
      const only = steps[0];
      if (only.action === "direct") {
        return { action: "direct", reply: "", title: only.title, cwd: only.cwd!, command: only.command! };
      }
      if (only.action === "continue") {
        const tid = only.threadId || replyTaskId || selected?.id;
        if (!tid) return chat("请先选中或指定要继续的工作。");
        return { action: "continue", reply: "", title: only.title, threadId: tid, prompt: only.prompt };
      }
      return {
        action: "start",
        reply: "",
        title: only.title,
        cwd: only.cwd,
        model: only.model,
        agentKind: only.agentKind,
        terminalMenuId: only.terminalMenuId,
        prompt: only.prompt,
      };
    }
    return { action: "chain", reply: "", title: title || steps[0].title, steps };
  }

  const followUp = /^(?:请)?(?:补充|更正|纠正|改为|继续|接着|顺便|改成|追加|再把|刚才|上一(?:个|条)|还要|另外还要|也要|再加|上面|同一个|follow[- ]?up|continue\b)/i.test(input);
  if (action === "continue" || (!cwd && !model && !terminalMenuId && (followUp || (selected && title === selected.title)))) {
    const targetThreadId = explicitThreadId || replyTaskId || selected?.id;
    if (!targetThreadId) return chat("请先选中要继续的工作。");
    return {
      action: "continue",
      reply: "",
      title: title || (targetThreadId === selected?.id ? selected.title : "续聊会话"),
      threadId: targetThreadId,
      prompt,
    };
  }
  if (!title) return chat("请说明要交付的目标。", form);
  return { action: "start", reply: "", title, cwd, model, agentKind, terminalMenuId, prompt };
}

// Never forward a model-generated brief, private preferences, conversation or
// slash command. Only this explicit user request goes to the selected workspace.
export function workInput(
  input: string,
  replyTo?: ReplyTarget,
  chainContext?: { name: string; step: number; total: number; prevResult?: string },
) {
  if (sensitive(input) || publicText(input) !== input.trim()) throw Error("请移除密钥和私有推理后再发送");
  const prefixParts: string[] = [];
  if (replyTo) {
    const refText = replyTo.kind === "task"
      ? `任务「${replyTo.title}」`
      : `${replyTo.role === "user" ? "用户消息" : "助手消息"}「${replyTo.snippet.slice(0, 100)}」`;
    if (!sensitive(refText)) {
      prefixParts.push(`针对引用：${publicText(refText)}`);
    }
  }
  if (chainContext) {
    let lineText = `任务链「${publicText(chainContext.name)}」第 ${chainContext.step}/${chainContext.total} 步`;
    if (chainContext.prevResult) {
      const safePrev = publicText(chainContext.prevResult).slice(0, 320);
      if (safePrev && !sensitive(safePrev)) lineText += `\n上一步结果：${safePrev}`;
    }
    prefixParts.push(lineText);
  }
  const header = prefixParts.length ? prefixParts.join("\n") + "\n\n" : "";
  return header + "用户本次任务（仅按原授权执行，保留所有审批）：\n" + input +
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
