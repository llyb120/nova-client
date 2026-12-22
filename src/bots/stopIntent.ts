import type { Bot, ChatLine, ReplyTarget, Task } from "./conversation.ts";
import { publicText } from "./privacy.ts";
import { referencedId, type RoutingContext, type RouteChoice } from "./routing.ts";

// A stop command comes only from the current human message. The model, a
// quoted instruction and an unattended receipt can never request cancellation.
const command = /^(?:算了[，, ]*)?(?:(?:麻烦|请|帮我|你|先)\s*)*(?:停(?:止|下|一下|掉)?|取消)(?:一下)?\s*(?:(?:这|那|当前|刚才的|这个|该)(?:个|项|步)?)?(?:任务|工作|会话|执行|等待)?(?:了|吧|啦|了吧)?[。！!\s]*$/;
const isCandidate = (t: Task) => !t.adopted && ["queued", "starting", "running", "cancelling"].includes(t.phase);
export function isDirectStop(input: string) {
  return command.test(input) || /^(?:please\s+)?(?:stop|cancel)(?: (?:this|the current) (?:work|task))?[.! ]*$/i.test(input);
}

type Stop = { task: Task } | { task?: undefined; reply: string; choices?: RouteChoice[] };
export function stopIntent(
  bot: Pick<Bot, "tasks"> & Partial<Pick<Bot, "lines">>, input: string,
  ref: ReplyTarget | undefined, route: RoutingContext, request?: string, quoted?: ChatLine | null,
): Stop | undefined {
  const named = input.match(/^(?:(?:麻烦|请|帮我|你|先)\s*)*(?:停止|停掉|取消)\s*(?:任务|工作)?\s*[「“《"]([^」”》"]{1,100})[」”》"](?:吧)?[。！!\s]*$/);
  if (!named && !isDirectStop(input)) {
    // Accept an exact typed choice as well as a click. Only the immediately
    // preceding human request can own the outstanding stop question.
    if (ref || !request || !bot.lines) return;
    const end = bot.lines.findIndex(l => l.id === request);
    if (end < 1) return;
    const before = bot.lines.slice(0, end);
    const user = before.findLast(l => l.role === "user");
    const choice = before.findLast(l => l.role === "assistant" && l.routeChoices)?.routeChoices;
    if (!choice?.stop || choice.request !== user?.id) return;
    const matches = choice.candidates.filter(c => c.title === input);
    if (matches.length !== 1) return;
    const task = bot.tasks.find(t => t.id === matches[0].id);
    return task && isCandidate(task) ? {task} : {reply:"该步骤已结束。"};
  }
  // “取消” on a question declines that choice. The question's topic
  // identifies context only and cannot authorize stopping a worker.
  if (ref?.kind === "message") {
    const source = quoted?.id === ref.id ? quoted : bot.lines?.find(l => l.id === ref.id);
    if (source?.askForm) return { reply: "已取消这次选择，原有工作不受影响。" };
    if (!source) return { reply: "找不到引用的消息，未停止工作。" };
  }
  const candidates = bot.tasks.filter(isCandidate);
  const pick = (list: Task[]): Stop => ({
    reply: "你想停止哪一项？",
    choices: list.slice(-6).reverse().map(t => ({
      kind: "task", id: t.id, title: publicText(t.stepTitle || t.title).slice(0, 100), phase: t.phase,
    })),
  });
  const id = ref ? referencedId(ref) : route.exactHumanTaskId;
  const target = id && bot.tasks.find(t => t.id === id);
  if (named) {
    const matches = candidates.filter(t => [t.title, t.stepTitle, t.matter?.title].includes(named[1]));
    if (ref && !matches.some(t => t.id === id)) return { reply: "引用和指定的工作不一致。请回复要停止的那项工作。" };
    if (!matches.length) return { reply: "没找到正在执行的同名工作。" };
    if (!ref) return matches.length === 1 ? { task: matches[0] } : pick(matches);
  }
  if (target && isCandidate(target)) {
    if (input.includes("等待") && target.phase !== "queued") return { reply: "这项工作没有在等待前置任务。" };
    return { task: target };
  }
  if (ref || id) return { reply: "这项工作目前没有可停止的步骤。" };
  const available = input.includes("等待") ? candidates.filter(t => t.phase === "queued") : candidates;
  if (!available.length) return { reply: "当前没有可停止的工作。" };
  // An intervening change of subject breaks focus, even with one live worker.
  return route.uniqueWork && available.length === 1 && route.uniqueWork.id === available[0].id
    ? { task: available[0] } : pick(available);
}
