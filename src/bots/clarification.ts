import type { ChatLine } from "./conversation.ts";
import { publicText, sensitive } from "./privacy.ts";

type Clarification = {
  request: string;
  question: string;
  answers: { question: string; answer: string }[];
  hasAttachments: boolean;
  incomplete?: boolean;
};

type ReadLine = (id: string) => Promise<ChatLine | undefined | null>;

export async function readClarification(quoted: ChatLine | undefined | null, read: ReadLine) {
  if (quoted?.role !== "assistant" || !quoted.askForm || !quoted.askSource) return;
  const turns: { source: ChatLine; question: string }[] = [];
  const seen = new Set<string>();
  let ask = quoted;
  let incomplete = false;
  while (ask.askSource) {
    if (turns.length >= 12 || seen.has(ask.id) || seen.has(ask.askSource)) {
      incomplete = true;
      break;
    }
    seen.add(ask.id);
    seen.add(ask.askSource);
    const source = await read(ask.askSource);
    if (source?.id !== ask.askSource || source.role !== "user" || source.preference || sensitive(source.text)) {
      incomplete = true;
      break;
    }
    // Memory recall can mark the user's own turn private. Its question may echo
    // recalled facts, while the user's own public words can still ground the answer.
    const question = ask.privateContext || source.privateContext || ask.preference || sensitive(ask.text)
      ? "" : publicText(ask.text).slice(0, 360);
    turns.push({ source, question });
    const reply = source.replyTo;
    if (reply?.kind !== "message" || reply.role !== "assistant") break;
    const previous = await read(reply.id);
    if (!previous || previous.id !== reply.id || previous.role !== "assistant") {
      incomplete = true;
      break;
    }
    if (!previous.askForm || !previous.askSource) break;
    const topic = ask.task ?? ask.topicTask;
    const previousTopic = previous.task ?? previous.topicTask;
    if (topic && previousTopic && topic !== previousTopic) break;
    ask = previous;
  }
  turns.reverse();
  const original = incomplete ? undefined : turns[0]?.source;
  const clarification: Clarification = {
    request: original ? publicText(original.text).slice(0, 600) : "",
    question: turns.at(-1)?.question || "",
    answers: turns.slice(1).map((turn, index) => ({
      question: turns[index].question,
      answer: publicText(turn.source.text).slice(0, 360),
    })),
    hasAttachments: turns.some(turn => (turn.source.attachmentCount ?? 0) > 0),
    ...(incomplete ? { incomplete: true } : {}),
  };
  return { original, clarification };
}

export function clarificationBrief(context: Clarification, brief?: string) {
  // workInput limits the brief to 1,200 characters. Reserve room for each
  // actual answer before appending optional model-generated notes.
  const root = "原请求：" + context.request.slice(0, context.answers.length ? 450 : 600);
  const question = context.question ? "本轮问题：" + context.question.slice(0, 240) : "";
  const budget = Math.floor((1200 - root.length - question.length - 2) / (context.answers.length || 1));
  const answers = context.answers.map(turn => {
    const label = turn.question.slice(0, Math.floor((budget - 8) / 3));
    const prefix = label ? label + " → " : "用户补充：";
    return (prefix + turn.answer).slice(0, budget - 1);
  });
  return [root, ...answers, question, brief].filter(Boolean).join("\n").slice(0, 1200);
}
