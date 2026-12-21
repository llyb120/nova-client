import type { Bot, Decision, ReplyTarget } from "./conversation.ts";
import { resolveBotDecision, publicText, sensitive, standalone, workWords } from "./conversation.ts";
import { referencedId, type RoutingContext } from "./routing.ts";

export type NativeHandoff = { handoff: true; packet: Record<string, unknown> };
type Source = { text: string; role: "user" | "assistant" };

// A compact, local source window. Never fetch work transcripts, memory, tool
// output or older history to populate the worker's prompt. A different human
// task is a hard boundary; unattended receipts never switch topics.
function sources(bot: Bot, current: string, task?: string): Source[] {
  const result: Source[] = [];
  const end = bot.lines.findIndex(l => l.id === current);
  if (end < 0) return result;
  let humanTurns = 0;
  for (let i = end - 1; i >= Math.max(bot.conciergeContextStart ?? 0, end - 10); i--) {
    const line = bot.lines[i];
    const topic = line.task ?? line.topicTask ?? referencedId(line.replyTo);
    if (line.role === "user") {
      if (++humanTurns > 3 || (topic && topic !== task)) break;
    }
    const owner = line.role === "assistant" ? bot.lines[i-1] : line;
    const ownerTopic = owner?.task ?? owner?.topicTask ?? referencedId(owner?.replyTo);
    if (!owner || owner.role !== "user" || owner.preference || owner.privateContext ||
        line.preference || line.privateContext || line.workUpdate || line.task ||
        (ownerTopic && ownerTopic !== task) || (topic && topic !== task) ||
        sensitive(line.text) || publicText(line.text) !== line.text.trim()) continue;
    result.push({text: line.text.slice(0, 1800), role: line.role});
  }
  return result;
}

export function resolveHandoff(raw: NativeHandoff, bot: Bot, request: string, input: string, ref: ReplyTarget | undefined, route: RoutingContext, hasAttachments = false): Decision {
  const p = raw.packet;
  if (p?.action !== "start" && p?.action !== "continue") {
    return { action:"chat", title:"", reply:"没有收到完整的工作请求，未执行。" };
  }
  const action = p.action;
  const result = resolveBotDecision({ action, title: input.slice(0,56) }, "", input, undefined, ref, route, !!p.action);
  if (result.action === "chat") return result;
  const scope = sources(bot, request, result.action === "continue" ? result.threadId : undefined);
  // Selected user quotes from older pages were already canonicalized on the host.
  if (ref?.kind === "message" && ref.role === "user" && !sensitive(ref.snippet) &&
      (!ref.task || (result.action === "continue" && ref.task === result.threadId))) scope.push({text:ref.snippet, role:"user"});
  const texts = [input, ...scope.map(source => source.text)];
  const ask = (): Decision => ({action:"chat",title:"",reply:"我还没派单。你具体想做哪一项，或要沿用前面哪条要求？"});
  const quotes = (v: unknown, n: number, lenientExplicitContinue = false): string[] | undefined => {
    if (v === undefined) return [];
    if (!Array.isArray(v) || v.length > n) return;
    const list: string[] = [];
    const forbidden = bot.lines
      .filter(l => l.preference || l.privateContext || l.workUpdate || (l.task && l.task !== (result.action === "continue" ? result.threadId : undefined)) || (l.topicTask && l.topicTask !== (result.action === "continue" ? result.threadId : undefined)))
      .map(l => l.text);
    for (const q of v) {
      if (typeof q !== "string" || !q.trim() || [...q].length > 240 || sensitive(q) ||
          publicText(q) !== q.trim()) return;
      const quote = q.trim();
      if (input.includes(quote)) continue;
      if (ref && ref.kind !== "message" && ref.title.includes(quote)) continue;
      if (!texts.some(s => s.includes(quote))) {
        // On an explicit user-confirmed continuation (e.g. clicking a task choice or quote-replying a task),
        // the target session already has its own transcript; drop benign model paraphrases unless they touch
        // private/other-task data, instead of refusing the user's explicit continuation.
        if (lenientExplicitContinue && !forbidden.some(f => f.includes(quote))) continue;
        return;
      }
      // Forward the containing clause, not a model-selected substring that
      // could turn “do not publish” into “publish”. Reject oversized context
      // rather than truncating a condition or serializing a conversation.
      const clause = scope.flatMap(s => s.text.split(/[。！？；;\n]+/))
        .find(part => part.includes(quote))?.trim();
      if (!clause || clause.length > 360) {
        if (lenientExplicitContinue) continue;
        return;
      }
      if (!list.includes(clause)) list.push(clause);
    }
    return list;
  };
  const allowLenientContinue = result.action === "continue" && p.action === "continue";
  const context = quotes(p.context, 6, allowLenientContinue), acceptance = quotes(p.acceptance, 3, allowLenientContinue);
  if (!context || !acceptance || context.join("\n").length > 1200 || acceptance.join("\n").length > 400) return ask();
  if (result.action === "start" && typeof p.title === "string" && p.title.trim() && p.title.length <= 56 &&
      texts.some(s => s.includes(p.title as string))) result.title = p.title.trim();
  if (result.action === "start" && !context.length && !acceptance.length && !hasAttachments &&
      (/^(?:做|就这么做|按方案来|行|好的?|可以|确认|do (?:it|that)|go ahead|ok(?:ay)?)[。！!. ]*$/i.test(input) ||
       /(?:[这那](?:两|几|个|些|份|组)(?:个|份)?(?:配置)?(?:文件|设置|需求|改动)|\b(?:those|these) (?:two |three )?(?:files|configs|changes)\b)/i.test(input)) &&
      !/[\w-]+\.[a-z][\w-]*/i.test(input)) return ask();
  if (result.action === "start" && p.delivery === "answer") result.background = true;
  if (context.length) result.brief = context.join("\n");
  if (acceptance.length) result.acceptance = acceptance.join("\n");
  if (result.action === "start" && typeof p.cwd === "string" && p.cwd) {
    // A model-selected working directory isn't authority. Require a whole
    // path literally named by the user and let Nova's ordinary checks apply.
    const cwd = p.cwd.trim();
    const userSources = [input, ...scope.filter(l => l.role === "user").map(l => l.text)];
    if (!/^(?:[a-z]:[\\/]|\/)/i.test(cwd) || !userSources.some(s =>
        (s.split(/[\s`"'“”‘’「」，,。；;：]+/).includes(cwd) || [`"${cwd}"`,`「${cwd}」`,`“${cwd}”`,`'${cwd}'`].some(q => s.includes(q))))) return ask();
    result.cwd = cwd;
  }
  return result;
}

// Reconsider only a proposed new session when a human topic already exists
// or the user's message may just be conversation. The check is tool-free and
// cannot initiate work, choose a thread, add instructions or widen permissions.
export async function checkNewGoal(
  proposed: Decision, bot: Bot, request: string, input: string, route: RoutingContext,
  check: (context: string) => Promise<string>,
): Promise<Decision> {
  if (proposed.action !== "start" || standalone.test(input) ||
      (bot.brain && bot.brain.mode !== "lightweight")) return proposed;
  const previous = route.previous;
  if (!previous && workWords.test(input)) return proposed;
  const task = previous && bot.tasks.find(t => t.id === previous.id && t.linked);
  const context = sources(bot, request, task?.id).slice(0, 4).reverse()
    .map(s => ({role:s.role, text:s.text.slice(0, 360)}));
  const focus = task && {
    title: publicText(task.title).slice(0, 100), phase:task.phase,
    question: task.phase === "waiting" ? task.question : undefined,
    result: task.phase === task.lastReceipt?.phase ? task.lastReceipt.result.slice(0, 260) : undefined,
  };
  const ask: Decision = {action:"chat", title:"", reply:focus
    ? `这件事是接着「${focus.title}」做，还是单独处理？`
    : "你希望我具体做哪件事？"};
  if (input.length > 4800) return proposed;
  try {
    const raw = await check(JSON.stringify({focus, context, input}));
    const verdict = JSON.parse(raw.trim().replace(/^```(?:json)?\s*|\s*```$/gi, ""));
    if (verdict?.intent === "new") return proposed;
    if (verdict?.intent === "same" && task) {
      // Keep the original session's own context, never import a different
      // brief, working directory or a model-proposed identifier.
      return {action:"continue", title:task.title, threadId:task.id};
    }
    if (verdict?.intent === "reply" && typeof verdict.reply === "string") {
      const reply = publicText(verdict.reply).trim();
      if (reply && !reply.includes("nova-action")) return { action:"chat", title:"", reply:reply.slice(0, 1600) };
    }
  } catch { /* An inconclusive check is never authority to open a session. */ }
  return ask;
}
