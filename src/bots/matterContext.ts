import { phases, stopped, taskMatter, type ChatLine, type Task } from "./conversation.ts";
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
) {
  const matter = taskMatter(parent);
  // A queued step already exists at launch time. Only its selected parent
  // and earlier steps can describe what led to this request.
  const chain = tasks.slice(0, tasks.findIndex(t => t.id === parent.id) + 1)
    .filter(t => taskMatter(t).id === matter.id);
  const root = chain[0];
  const recent = chain.reverse().filter(t => t.phase !== "cancelling" &&
    (!stopped(t.phase) || (t.phase === "cancelled" && t.supersededBy)));
  // Keep the original goal as well as recent corrections even after paging.
  const requests = [...new Set(recent.map(t => t.request))].slice(0, 5);
  if (root && recent.includes(root) && !requests.includes(root.request)) requests.push(root.request);
  const rows = await Promise.all(requests.map(read));
  const seen = new Set<string>();
  const turns: string[] = [];
  const results: string[] = [];
  const notes: string[] = [];
  let title = "";
  for (const [i, request] of requests.entries()) {
    const task = recent.find(t => t.request === request)!;
    const row = rows[i];
    if (row?.id !== request || row.role !== "user" || row.preference ||
        (row.topicTask && row.topicTask !== task.id) || (row.task && row.task !== task.id)) continue;
    const text = excerpt(row.text, 420);
    if (!text) continue;
    if (!seen.has(text)) turns.push(text);
    seen.add(text);
    // Recalling memory marks even an ordinary user message privateContext.
    // The line itself is the user's input; generated notes may echo memory.
    if (row.privateContext) continue;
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
