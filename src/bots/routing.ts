import type { Bot, ChatLine, ReplyTarget, Task } from "./conversation.ts";
import { publicText } from "./privacy.ts";

export type RouteChoice = Extract<ReplyTarget, { kind: "task" | "session" }>;

const normalize = (text: string) => text.normalize("NFKC").trim().toLocaleLowerCase();
const follow = /(?:继续|续聊|续做|补充|补上|补个|补一下|追加|更正|纠正|改为|改成|接着|顺便|再把|同一个|再查|再看|重查|重新查|再试|重试|再跑|重新跑)|\b(?:continue|follow up|add to (?:that|the same)|recheck|retry)\b/i;
// Only a complete, object-less instruction can override a proposed new
// goal. A cue such as “顺便” inside a longer request is evidence, not scope.
export const followUpOnly = /^(?:(?:请|帮我|那就|麻烦|你)\s*)*(?:(?:用|改用|换成|使用)\s*[^，,。！？?\n]{1,32}做[，,]\s*)?(?:继续|接着|再试|重试|重做|重跑|(?:重新|再)(?:看看?|查查?|跑跑?|做做?|试试?|检查|验证|复核|复查)|continue|retry|recheck)(?:一下|下|一次|一遍|吧|呢|刚才的)?[。！!\s]*$/i;
const contextual = /(?:刚才|刚刚|前面|刚说的|上一个|那项|那个|这项|这条|这个|上次)|\b(?:previous|that one|same session)\b/i;
// Keep status requests observational even if the model mistakenly proposes
// work. Only match an entire question, never a clause of a compound request.
const progress = /^(?:(?:请问|现在|目前|刚才的|这个|那个|任务)\s*)*(?:(?:进度|进展|状态|结果)(?:如何|怎样|怎么样|呢)?|(?:完成|结束|通过|(?:做|处理|弄|搞|改|修|跑)?(?:好|完))(?:了吗|了没(?:有)?|没(?:有)?|了[？?])|(?:做|处理|跑)?到哪(?:一步|里)?了|(?:做|处理|跑|改|修)得怎么样了|怎么样了|还要多久|还有多久|有(?:什么)?(?:新)?进展(?:吗|没(?:有)?)?)[?？。!！\s]*$/;
export function isProgressQuestion(input: string) {
  const text = normalize(input);
  return progress.test(text) || /^(?:any updates?|status(?: update)?|is (?:it|that) (?:done|ready|finished)|how(?:'s| is) it going)[?!. ]*$/i.test(text);
}
const citedName = /(?:在|向|给|到)\s*[「“《"]([^」”》"]{1,100})[」”》"]\s*(?:这个|那个|这条|那条)?\s*(?:会话|任务|工作)|(?:会话|任务|工作)\s*[「“《"]([^」”》"]{1,100})[」”》"]/;
export function sessionNameInInput(input: string) {
  const match = input.match(citedName);
  return match ? normalize(match[1] ?? match[2]) : undefined;
}
export const referencedId = (reply?: ReplyTarget) => reply?.kind === "message" ? reply.task : reply?.id;

export function latestVisibleHumanTurn(bot: Pick<Bot, "tasks" | "lines">): Bot["lastHumanTurn"] {
  const recentUser = bot.lines.findLast(l => l.role === "user" && !l.preference);
  if (!recentUser) return undefined;
  if (recentUser.topicTasks?.length) return { id: recentUser.id };
  const task = recentUser.topicTask || referencedId(recentUser.replyTo) ||
    bot.tasks.find(t => t.linked && (t.id === recentUser.id || t.request === recentUser.id))?.id;
  return { id: recentUser.id, task };
}

function taskChoice(task: Task): RouteChoice {
  return { kind: "task", id: task.id, title: publicText(task.matter?.title ?? task.title).slice(0, 100), phase: task.phase };
}

const genericShortInput = /^(?:看看|看下|查一下|查下|再查下|查查|实现|修复|修改|测试|处理|确认|好的?|可以|行|继续|补充|追加|开始|结束|完成|什么|怎么|为什么|帮我|请)$/;
const retryIntent = /(?:重试|再试|重跑|重新跑|恢复|重启|继续刚才|接着刚才|\b(?:retry|resume|restart)\b)/i;
export function narrowsScope(input: string) {
  return !/另一个|另一项|新任务|其他项目|另外|独立|单独开/.test(input)
    && /^(?:(?:那|你|请|先|这次|现在|还是|就)\s*)*(?:只|仅)(?:需要|用|要)?(?:看|查|统计|算|保留|考虑|检查|处理|改|做|验证|包含|限于)[^？?\n]{1,100}$/.test(input);
}

// Compare whole goals, not overlapping keywords. Keep repository names,
// time ranges, numbers and other constraints intact.
function goalKey(text: string) {
  return normalize(text).replace(/[。!！?？\s]+$/g, "")
    .replace(/^(?:(?:请你|请|麻烦|帮我|给我|再帮我)\s*)+/, "")
    .replace(/^(?:重新|再)(?=统计|查|看|算|检查|验证|测试|执行|生成|导出|跑)/, "")
    .replace(/^(?:查查看|查查|查看|查询|看看|查|看)(?:一下|下)?\s*/, "查询")
    .replace(/^(统计|检查|测试|验证)(?:一下|下)\s*/, "$1")
    .replace(/今日/g, "今天").replace(/昨日/g, "昨天")
    .replace(/(?:我)?(今天|昨天|本周|上周|本月|上月)(?:一共|总共|的)?/g, "$1")
    .replace(/提交了?多少代码|代码提交量/g, "提交代码量")
    .replace(/^查询(?=.*提交代码量)/, "统计");
}
const isStoppedPhase = (phase?: Task["phase"]) => phase === "cancelled" || phase === "interrupted";
const escapeRegExp = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

function keywordMatchesTitle(title: string, query: string): boolean {
  const cleanTitle = title.replace(/^bot\s*[·:：-]\s*/i, "");
  if (!cleanTitle || query.length < 2 || query.length > 24) return false;
  if (/^[a-z0-9_-]+$/i.test(query)) {
    return new RegExp(`(?:^|[^a-z0-9_-])${escapeRegExp(query)}(?:$|[^a-z0-9_-])`, "i").test(cleanTitle);
  }
  return cleanTitle.includes(query);
}

export function buildRouting(
  bot: Pick<Bot, "tasks" | "lines" | "lastHumanTurn">,
  input: string,
  namedMatches: RouteChoice[] = [],
) {
  // A matter is one routing choice, regardless of how many sessions ran.
  const steps = bot.tasks.filter(t => t.linked || t.phase === "starting" || t.phase === "queued");
  const key = (t: Task) => t.matter?.id ?? t.chain?.id ?? t.id;
  const latest = new Map<string, RouteChoice>();
  for (const t of steps) {
    latest.delete(key(t));
    latest.set(key(t), taskChoice(t));
  }
  const own = [...latest.values()];
  const activeOwn = own.filter(t => !(t.kind === "task" && isStoppedPhase(t.phase)));
  const byId = new Map(steps.map(t => [t.id, latest.get(key(t))!]));
  const named = sessionNameInInput(input);
  const comparable = normalize(input);
  let matches = own.filter(t => {
    const title = normalize(t.title);
    return named ? title === named : title.length >= 2 && comparable.includes(title);
  });
  if (named) matches = [...new Map([...matches, ...namedMatches].map(t => [t.id, t])).values()];
  // A more recent human turn with no work topic also overrides old focus.
  // A manually stopped/interrupted task drops implicit conversational focus unless
  // the user explicitly asks about status or asks to retry/resume it.
  const human = latestVisibleHumanTurn(bot) ?? bot.lastHumanTurn;
  const visibleId = human?.task;
  const rawPrevious = visibleId ? byId.get(visibleId) : undefined;
  const statusOnly = isProgressQuestion(input) || matches.some(({title}) => {
    const name = normalize(title);
    if (!name) return false;
    const remainder = comparable.replace(citedName, "").replace(name, "").replace(/[「」“”《》"]/g, "").trim();
    return isProgressQuestion(remainder.replace(/^的/, ""));
  });
  const narrows = narrowsScope(comparable);
  const recheck = followUpOnly.test(comparable) && /重|再|retry|recheck/.test(comparable);
  const wantsRetry = retryIntent.test(input) || recheck;
  const previous = rawPrevious && (!(rawPrevious.kind === "task" && isStoppedPhase(rawPrevious.phase)) || statusOnly || wantsRetry)
    ? rawPrevious
    : narrows && rawPrevious?.kind === "task" && rawPrevious.phase === "interrupted" ? rawPrevious
    : undefined;
  const follows = (!!own.length && followUpOnly.test(comparable)) || follow.test(input) || (narrows && !!previous) || (contextual.test(input) && /(?:修|改|测|看|查|跑|调|处理|做|用)/.test(input));
  // Repeating the actual request is an explicit retry even when the Bot
  // previously cleared focus on cancellation. Never infer it from its new title.
  const goal = goalKey(comparable);
  let repeated: RouteChoice | undefined;
  if (!named && !statusOnly && goal.length >= 5 && !followUpOnly.test(comparable) && comparable.length <= 500) {
    const day = new Date().toDateString();
    const dated = /今天|昨天|本周|本月|上周|上月|today|yesterday/.test(goal);
    const requests = new Map(bot.lines.filter(l => l.role === "user" && !l.preference).map(l => [l.id, l]));
    const hits = new Set<RouteChoice>();
    for (const t of steps) {
      if (dated && new Date(t.started).toDateString() !== day) continue;
      const row = requests.get(t.priorRequests?.[0] ?? t.request);
      if (row?.attachmentCount || t.adopted) continue;
      if ((row && goalKey(row.text) === goal) || goalKey(t.matter?.title ?? t.title) === goal) {
        hits.add(byId.get(t.id)!);
      }
    }
    if (hits.size === 1) repeated = [...hits][0];
  }
  // Short distinctive keyword replies (e.g. "lyra" for "Bot · 看看lyra怎么实现的") match active/completed titles directly.
  if (!named && !statusOnly && !matches.length && !follows && !contextual.test(input) && !genericShortInput.test(comparable)) {
    matches = activeOwn.filter(t => keywordMatchesTitle(normalize(t.title), comparable));
  }
  // Answers are grounded in an outstanding user question, not their first
  // word. A preference like "用…" must not resurrect an unrelated old task.
  const waiting = previous?.kind === "task" && previous.phase === "waiting"
    ? bot.tasks.find(t => t.id === previous.id && !t.approval && !t.answeredBy && !t.questionSkipped) : undefined;
  // Only a literal option can override an accidental "start". For free text
  // the model sees the pending question and can choose to continue as usual.
  const shortAnswer = !!waiting?.question && comparable.length >= 1 &&
    normalize(waiting.question).split(/[\s,、/|:;?。！“”「」]+|或者|还是|或/).includes(comparable);
  // Keep an explanation of the last result on topic without turning the
  // explanation itself into a request to rerun anything.
  const related = follows || shortAnswer || statusOnly || contextual.test(input)
    || /^(?:为啥|为什么|为何|怎么)(?:没|不|还|又|会|这样|回事)/.test(comparable);
  // Autonomous receipts must not move the human conversational focus.
  const target = repeated ?? (matches.length === 1 ? matches[0]
    : matches.length || named ? undefined
    : related && previous ? previous
    : undefined);
  const choices = (matches.length ? matches : named ? [] : activeOwn.slice().reverse()).slice(0, 6);
  return { follows, shortAnswer, statusOnly, named, matches, target, previous, choices, repeated,
    // previous is grouped by matter, whereas a stop applies to one exact step.
    exactHumanTaskId: visibleId,
    uniqueWork: !human && activeOwn.length === 1 ? activeOwn[0] : undefined };
}

export type RoutingContext = ReturnType<typeof buildRouting>;

export function routePacket(route: RoutingContext) {
  return (route.matches.length ? route.matches : route.target ? [route.target] : route.choices).map(target => ({
    title: target.title,
    status: target.kind === "task" ? target.phase : undefined,
  }));
}

export const sessionTitleMatches = (title: string, named: string) => normalize(title) === named;

// An option belongs to one unanswered request. Autonomous receipts may land
// in between, but another human message (even on the same topic) expires it.
export function pendingRouteChoiceRequestId(bot: Pick<Bot, "lines">, request: string, target?: RouteChoice): string | undefined {
  if (!target) return;
  const end = bot.lines.findIndex(l => l.id === request && l.role === "user");
  if (end <= 0) return;
  const earlier = bot.lines.slice(0, end);
  const index = earlier.findLastIndex(l => l.role === "user");
  if (index < 0) return;
  const original = earlier[index];
  const choice = earlier.slice(index + 1).findLast(l => l.role === "assistant" && l.routeChoices)?.routeChoices;
  if (!choice || choice.stop || choice.request !== original.id || !choice.candidates.some(c => c.id === target.id && c.kind === target.kind)) return;
  return original.id;
}

export function pendingRouteChoice(bot: Pick<Bot, "lines">, request: string, target?: RouteChoice) {
  const reqId = pendingRouteChoiceRequestId(bot, request, target);
  if (!reqId) return;
  const original = bot.lines.find(l => l.id === reqId && l.role === "user");
  if (!original) return;
  const choice = bot.lines.findLast(l => l.role === "assistant" && l.routeChoices?.request === reqId)?.routeChoices;
  return { text: original.text, needsFiles: !!choice?.hasAttachments };
}

function matchesAskOption(line: ChatLine, input: string) {
  const fields = line.askForm?.fields;
  if (line.role !== "assistant" || fields?.length !== 1) return false;
  return fields[0].options?.some(option => option.value === input || option.label === input) === true;
}

export function clarificationReference(
  bot: Pick<Bot, "lines" | "lastHumanTurn" | "skippedAsks">,
  input: string,
  explicit?: ReplyTarget,
): ReplyTarget | undefined {
  if (explicit) return explicit;
  const index = bot.lines.findLastIndex(line => line.role === "user");
  const source = bot.lines[index]?.id ?? bot.lastHumanTurn?.id;
  if (!source) return;
  const skipped = new Set(bot.skippedAsks);
  const matches = bot.lines.slice(index + 1).filter(line =>
    !line.askForm?.skipped && !skipped.has(line.id) &&
    (line.askSource === source || (!line.askSource && index >= 0 && !line.task && !line.workUpdate))
    && matchesAskOption(line, input));
  if (matches.length !== 1) return;
  return { kind: "message", id: matches[0].id, role: "assistant", snippet: "" };
}

export function isExecutorClarificationChoice(line: ChatLine | undefined | null, input: string) {
  return line?.askPurpose === "executor" && matchesAskOption(line, input);
}
