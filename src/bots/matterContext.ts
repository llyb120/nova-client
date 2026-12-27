import { phases, stopped, taskMatter, compoundRequestSource, compoundContextLine, hasCompoundRequestBinding, type ChatLine, type Task } from "./conversation.ts";
import { readClarification } from "./clarification.ts";
import { publicText, sensitive } from "./privacy.ts";

function excerpt(text: string | undefined, limit: number) {
  if (!text || sensitive(text)) return "";
  const clean = publicText(text);
  if (clean.length <= limit) return clean;
  // A qualification or a correction often comes at the end of a long message.
  const tail = Math.floor(limit / 3);
  return clean.slice(0, limit - tail - 3) + "[…]" + clean.slice(-tail);
}

export async function priorMatterContext(
  tasks: Task[], parent: Task, read: (request: string) => Promise<ChatLine | null | undefined>,
  visible: ChatLine[] = [],
) {
  const matter = taskMatter(parent);
  // A queued step already exists at launch time. Only its selected parent
  // and earlier steps can describe what led to this request.
  const chain = tasks.slice(0, tasks.findIndex(t => t.id === parent.id) + 1)
    .filter(t => taskMatter(t).id === matter.id);
  const root = chain[0];
  // The host only passes a stopped parent when the user chose to retry it.
  // Its user goal can explain a short correction. Never include its output.
  const recent = chain.reverse().filter(t => t.phase !== "cancelling" &&
    (!stopped(t.phase) || t.id === parent.id || (t.phase === "cancelled" && t.supersededBy)));
  // Keep the original goal as well as recent corrections even after paging.
  const requestIds = (t: Task) => [t.request, ...[...(t.priorRequests ?? [])].reverse()];
  const requests = [...new Set(recent.flatMap(requestIds))].slice(0, 5);
  const original = root && recent.includes(root) ? root.priorRequests?.[0] ?? root.request : undefined;
  if (original && !requests.includes(original)) requests.push(original);
  const allowed = new Set(recent.map(t => t.id));
  const excluded = new Set(tasks.filter(t => !allowed.has(t.id)).flatMap(requestIds));
  const cache = new Map<string, ChatLine | null | undefined>(visible.map(l => [l.id, l]));
  let remaining = 6;
  const ownerOf = (id:string) => recent.find(t => t.request === id || t.priorRequests?.includes(id));
  const rootTask = original ? ownerOf(original) : undefined;
  const originalRead = original && rootTask ? compoundRequestSource(rootTask, original)?.root ?? original : original;
  async function readRow(id:string) {
    if (excluded.has(id)) return;
    if (!cache.has(id)) {
      const reserveRoot = originalRead && id !== originalRead && !cache.has(originalRead);
      if (remaining <= (reserveRoot ? 1 : 0)) return;
      remaining--;
      cache.set(id, await read(id));
    }
    const l = cache.get(id);
    if (l?.id === id) return l;
  }
  async function lookup(id: string) {
    const l = await readRow(id);
    if (l && !l.topicTasks?.length && (!l.task || allowed.has(l.task)) && (!l.topicTask || allowed.has(l.topicTask))) return l;
  }
  async function userRequest(task:Task, request:string) {
    if (excluded.has(request)) return;
    const source = compoundRequestSource(task, request);
    if (!source) return hasCompoundRequestBinding(task,request)?undefined:lookup(request);
    const root = await readRow(source.root);
    // An archived worker must still read and verify the original user row,
    // never use a generated worker prompt or reconstruct a sibling's span.
    if (root) return compoundContextLine(source, root);
  }
  const seen = new Set<string>();
  const turns: string[] = [];
  function addTurn(text: string, label = "", original = false) {
    const entry = label + text;
    if (!text || seen.has(entry)) return;
    turns.push(original ? "原请求：" + entry : entry);
    seen.add(entry);
  }
  const results: string[] = [];
  const notes: string[] = [];
  let title = "";
  for (const request of requests) {
    const task = ownerOf(request)!;
    const row = await userRequest(task, request);
    if (row?.role !== "user" || row.preference ||
        (row.topicTask && row.topicTask !== task.id) || (row.task && row.task !== task.id)) continue;
    const text = excerpt(row.text, 420);
    if (!text) continue;
    let privateNotes = row.privateContext;
    const reply = row.replyTo;
    if (reply?.kind === "message" && reply.role === "assistant") {
      // Only follow verified askForm -> askSource links. A quote snippet,
      // assistant answer, or another matter's card is never a user request.
      const readSource = async (id: string) => {
        const l = await lookup(id);
        if (!l || l.privateContext || l.preference || sensitive(l.text)) privateNotes = true;
        const ref = l?.replyTo;
        const owner = ref?.kind === "message" ? ref.task : ref?.id;
        if (owner && !allowed.has(owner) && !(ref?.kind === "session" && owner === matter.id)) return;
        // readClarification limits prior answers to 360 characters. Keep the
        // end of a long answer, where the user may have narrowed the scope.
        if (l?.role === "user" && l.text.length > 360 && !sensitive(l.text)) {
          return { ...l, text: excerpt(l.text, 360) };
        }
        return l;
      };
      const ask = !reply.task || allowed.has(reply.task) ? await readSource(reply.id) : undefined;
      const history = await readClarification(ask, readSource);
      if (!ask || history?.clarification.incomplete) privateNotes = true;
      if (history) {
        const { question, answers } = history.clarification;
        const answerLabel = (q: string) => q ? "回答「" + excerpt(q, 80) + "」：" : "";
        addTurn(text, answerLabel(question));
        if (history.original) addTurn(excerpt(cache.get(history.original.id)?.text, 420), "", true);
        for (const answer of answers.reverse()) addTurn(answer.answer, answerLabel(answer.question));
      } else addTurn(text);
    } else addTurn(text);
    // Recalling memory marks even an ordinary user message privateContext.
    // The line itself is the user's input; generated notes may echo memory.
    if (privateNotes || request !== task.request) continue;
    if (task === root) title = excerpt(matter.title, 100);
    // An executor switch can replace the session while its user's original
    // constraints still apply. Only forward results from surviving sessions.
    if (stopped(task.phase)) continue;
    if (task === root || task.id === parent.id) notes.push(excerpt(task.sourceNotes, 1620));
    if (results.length < 4) {
      const result = excerpt(task.question || task.lastReceipt?.result, 240);
      const label = excerpt(task.stepTitle || task.title, 60);
      const state = task.question ? "待确认" : phases[task.lastReceipt?.phase ?? task.phase];
      if (result || (label && !text.startsWith(label) && recent.length > 1)) {
        results.push((label && !text.startsWith(label) ? `「${label}」` : "") +
          state + (result ? "：" + result : ""));
      }
    }
  }
  if (!turns.length) return "";
  return [
    "本事项用户原话（由近到远，冲突以较新要求为准）：", ...turns.map(t => "- " + t),
    title && !turns.some(t => t.startsWith(title)) ? "原事项：" + title : "",
    ...new Set(notes.filter(n => n && !seen.has(n))),
    ...results,
  ].filter(Boolean).join("\n").slice(0, 4800);
}
