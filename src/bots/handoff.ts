import { analyzeRecipients, type RecipientAuthorization } from "./compound.ts";
import { privateForAutomation } from "./privacy.ts";
import type { Bot, Decision, ReplyTarget, Task } from "./conversation.ts";
import { active, discussionOnly, hasWaitForCompletionIntent, isStoppedMatter, resolveBotDecision, publicText, queued, sensitive, standalone, taskMatter, workMatters, workWords } from "./conversation.ts";
import { followUpOnly, narrowsScope, referencedId, type RoutingContext } from "./routing.ts";
import { matchesOperation, operationPreference } from "./memory.ts";

// A short delegation can refer to a discussion that has no worker yet.
// Bind it to a verified human turn instead of borrowing a recent matter.
const investigateDiscussion = /^(?:(?:你|请|帮我|那就|麻烦)\s*)*(?:(?:用|让|叫|找|派)\s*(?:个|一个)?\s*(?:子\s*agent|subagent|子智能体|子代理)\s*)?(?:查查|查一下|看一看|看看|核实一下|调研一下|调查一下)(?:吧|呢)?[！!。\s]*$/i;
const adoptPlan = /^(?:(?:好[的吧]?|可以|行|那就|就)[，,\s]*)*(?:这么做|按(?:你说的|刚才的|这个|上面的|这套)?(?:方案|建议|思路)?(?:来|做|实施|实现)|照这个做|开始做)[！!。\s]*$/;

const retryStoppedIntent = /(?:重试|再试|重跑|重新跑|恢复|重启|继续刚才|接着刚才|\b(?:retry|resume|restart)\b)/i;

export type NativeHandoff = { handoff: true; packet: Record<string, unknown> };
type Source = { text: string; role: "user" | "assistant" };

const cleanField = (v: unknown, max: number): string | undefined => {
  if (typeof v !== "string") return undefined;
  const cleaned = publicText(v).trim();
  if (!cleaned || sensitive(cleaned)) return undefined;
  return cleaned.slice(0, max);
};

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
      if (++humanTurns > 3 || line.topicTasks?.length || (topic && topic !== task)) break;
    }
    const owner = line.role === "assistant" ? bot.lines[i-1] : line;
    const ownerTopic = owner?.task ?? owner?.topicTask ?? referencedId(owner?.replyTo);
    const blockedPrivate = line.role === "assistant"
      ? (!!owner?.privateContext || !!line.privateContext)
      : false;
    if (!owner || owner.role !== "user" || owner.preference ||
        line.preference || blockedPrivate || line.workUpdate || line.task || line.topicTasks?.length || owner.topicTasks?.length ||
        (ownerTopic && ownerTopic !== task) || (topic && topic !== task) ||
        sensitive(line.text) || publicText(line.text) !== line.text.trim()) continue;
    result.push({text: line.text.slice(0, 1800), role: line.role});
  }
  return result;
}

export type HandoffTurnContext = {
  knownCwds?: readonly string[];
  historyTexts?: readonly string[];
  recipients?:RecipientAuthorization;
};

const normPath = (raw: string) => {
  const s = raw.trim().replace(/[\\/]+$/, "").replace(/\\/g, "/");
  return /^[a-z]:/i.test(s) ? s.toLowerCase() : s;
};

const titleKey = (title: string) => title.normalize("NFKC").trim().toLocaleLowerCase();
const editVerb = /(?:修复|修改|改动|改|更新|调整|编辑|替换|换|处理|重写|删除)/;

// Detect a list of write recipients, not mere co-occurrence. "Add a link
// to B in A" and "when B completes, update A" both have one destination.
function jointlyChanges(text: string, route: RoutingContext) {
  const names = [...new Set(route.matches.map(m => titleKey(m.title)))];
  if (names.length < 2) return false;
  let marked = titleKey(text).replaceAll("\u0001", "");
  for (const name of names.sort((a, b) => b.length - a.length)) marked = marked.replaceAll(name, "\u0001");
  const group = /\u0001[」”》"\s]*(?:(?:和|及|与|跟|以及|还有|、|,|&|and)[「“《"\s]*\u0001[」”》"\s]*)+/i.exec(marked);
  if (!group) return false;
  const before = marked.slice(0, group.index), after = marked.slice(group.index + group[0].length);
  const predicate = after.split(/[,。;！？?!\n]/, 1)[0].trim();
  // Commas also open contrast clauses: "only edit A, B is a reference".
  // A comma alone is never proof of two write targets. A shared field can
  // sit between an actual list and its predicate ("A and B's headers").
  const sharedChange = new RegExp("^(?:的.{1,48}?)?(?:都|分别|各自|一起|共同|同时|均)(?:要|需要|得|应当|应该)?"+editVerb.source);
  return sharedChange.test(predicate) || /^(?:的.{1,48}?)(?:改成|换成|更新为|替换为|改为)/.test(predicate) ||
    (!group[0].includes(",") && new RegExp(editVerb.source + "(?:一下|这两个|这两项)?\\s*$").test(before));
}

// A literal exclusive amendment is a human choice, not a model-proposed
// session ID. Resolve only a positive, single named object with an actual
// instruction. Ordinary object-less narrowing still uses the existing focus.
function namedAmendment(
  input: string, bot: Bot, route: RoutingContext, ref: ReplyTarget | undefined,
  packet: Record<string, unknown>, hasAttachments: boolean, authorization:RecipientAuthorization,
): Decision | undefined {
  const text = input.normalize("NFKC").trim();
  const scope = /^(?:(?:请|帮我|这次|现在|先|就)\s*)*((?:不(?:是|要)?|别)?(?:只|仅)(?:要|需要)?(?:修改|改动|改|调整|处理))\s*(.*)$/s.exec(text);
  const ask = (reply: string): Decision => ({action:"chat", title:"", reply});
  const asksWhich = () => ask("你想改哪一项？可以直接引用那项工作的消息，其他工作先保持不变。");
  if (authorization.kind==="held") return ask("明白，相关工作保持原样，未派发新的操作。");
  if (authorization.kind==="answer") return {action:"chat",title:"",reply:"可以先比较现有资料，不进行修改。",needsAnswer:true};
  if (authorization.kind==="group") return ask("这条消息涉及多项工作，不能只派给其中一项。请分别确认每项的目标和改动，暂未派发。");
  if(authorization.kind==="single"){
    const task=bot.tasks.find(t=>t.id===authorization.target&&t.linked);
    const selected=referencedId(ref);
    if(!task || (ref&&selected!==task.id&&selected!==taskMatter(task).id) ||
      (hasAttachments&&!selected&&packet.matter_id!==task.id&&packet.matter_id!==taskMatter(task).id))
      return ask("这项工作当前无法安全对应，暂未派发。请确认目标工作。");
    const candidate=route.matches.find(m=>m.kind==="task"&&m.id===task.id);
    if(!candidate)return asksWhich();
    if(authorization.exclusive&&!scope)return asksWhich();
    if(!authorization.exclusive){
    // A modern proposal may carry context. Discard generated supplements
    // (the exact human request will be used), but retain the established
    // cross-matter/private/compound-source rejection rather than silently
    // accepting a proposal that explicitly attempted to use such material.
    const forbidden=bot.lines.filter((l,i)=>l.preference||
      l.role==="assistant"&&(l.privateContext||bot.lines[i-1]?.privateContext)||
      l.workUpdate||l.topicTasks?.length||l.task&&l.task!==task.id||l.topicTask&&l.topicTask!==task.id).map(l=>l.text);
    for(const [values,limit] of [[packet.context,6],[packet.acceptance,3]] as const){
      if(values===undefined)continue;
      if(!Array.isArray(values)||values.length>limit||values.some(q=>typeof q!=="string"||!q.trim()||[...q].length>240||sensitive(q)||
        publicText(q)!==q.trim()||!input.toLowerCase().includes(q.trim().toLowerCase())&&forbidden.some(t=>t.includes(q.trim()))))
        return ask("这次补充包含无法用于目标工作的上下文，暂未派发。");
    }
    // Rebuild from the literal human target and current binding, regardless
    // of the model's old matter ID, cwd, dependencies or generated prompt.
    return {action:"continue",threadId:task.id,matterId:taskMatter(task).id,title:candidate.title,resolved:candidate,scopedAmendment:true};
    }
  }

  if (route.matches.length > 1 && !route.named && !standalone.test(text) &&
      !discussionOnly(text, packet.delivery === "answer") &&
      (jointlyChanges(text, route) || (!ref && /(?:不要|别)(?:修改|改).+[,，;；].*(?:只|仅)改/.test(text))))
    return ask("这条消息提到了多项工作，我还没有派发。你想先处理哪一项？");
  if (!scope) return;
  if (discussionOnly(input, packet.delivery === "answer")) return;
  const projectChange = /(?:其他|另(?:外|一个)|别的|切换|跨)\s*(?:的)?(?:项目|仓库|工作区)|(?:^|[\s，,])(?:[a-z]:[\\/]|\/)[^\s]+/i.test(text);
  const [subject, ...clauses] = scope[2].split(/[，,。;；:：!！\n]+/).map(x => x.trim()).filter(Boolean);
  const name = subject?.replace(/^[「“《"](.+)[」”》"]$/, "$1").trim().toLocaleLowerCase();
  if (!route.matches.length) {
    // An unlinked/reserved worker cannot be borrowed. Conversely "only
    // change indentation; use four spaces" names no matter, and remains
    // an ordinary scope correction on the user's current work.
    const unavailable = bot.tasks.some(t => !t.linked &&
      taskMatter(t).title.normalize("NFKC").trim().toLocaleLowerCase() === name);
    if (projectChange || unavailable || (!ref && /^[「“《"]/.test(subject ?? ""))) return asksWhich();
    return;
  }
  const selected = referencedId(ref);
  const recipients = route.matches.filter(m => name === titleKey(m.title) || name?.startsWith(titleKey(m.title) + "的"));
  const candidate = recipients.length === 1 ? recipients[0] : selected ? recipients.find(c => c.id === selected) : undefined;
  const task = candidate?.kind === "task" ? bot.tasks.find(t => t.id === candidate.id && t.linked) : undefined;
  if (!task || !candidate || /^[不别]/.test(scope[1]) || projectChange ||
      !task.project || task.approval || task.adopted || task.supersededBy || !["running","done"].includes(task.phase) ||
      (ref && selected !== task.id && selected !== taskMatter(task).id)) return asksWhich();

  const peers = route.matches.filter(m => titleKey(m.title) !== titleKey(candidate.title));
  let waitFor: string[] | undefined;
  if (hasWaitForCompletionIntent(text)) {
    // Only bind an explicit, uniquely named waiting condition to a real
    // dependency. A provider's wait_for on its own is never transferred.
    const dependencyNames = peers.filter(m => clauses.some(c => {
      const at = titleKey(c).indexOf(titleKey(m.title));
      if (at < 0) return false;
      const before = titleKey(c).slice(0, at), after = titleKey(c).slice(at + titleKey(m.title).length);
      return /(?:等|待|^)[「“《"\s]*$/.test(before) && /^[」”》"\s]*(?:完成|结束|跑完|做完|处理完|修完|测试完|出结果|好了)/.test(after);
    }));
    if (dependencyNames.length !== 1 || peers.length !== 1 || dependencyNames[0].kind !== "task" ||
        !bot.tasks.some(t => t.id === dependencyNames[0].id && t.linked)) return asksWhich();
    waitFor = [dependencyNames[0].id];
  } else if (peers.some(m => clauses.some(c => {
    const clause = titleKey(c), name = titleKey(m.title), at = clause.indexOf(name);
    if (at < 0) return false;
    // "参考B"/"保留B" aren't requests to change B. An explicit second edit
    // ("并修改B" or "B也要改") is outside this single dispatch.
    const before = clause.slice(0, at), after = clause.slice(at + name.length);
    return !/(?:不要|别|不必|不)(?:修改|改|动)$/.test(before) &&
      (new RegExp(editVerb.source + "$").test(before) ||
       new RegExp("^(?:也|还|同样)(?:要|需|得)?"+editVerb.source).test(after));
  }))) return asksWhich();
  // Punctuation separates qualifications as well as actions. Keep every
  // word of the user's original message; a preservation clause doesn't
  // introduce a second recipient or require a clarification.
  const work = [name?.slice(titleKey(candidate.title).length + 1) ?? "", ...clauses].filter(c => c &&
    !/^(?:其他|其余|其他的|其他事项)(?:照常|不变|不动|继续)(?:即可)?$/.test(c));
  if (!work.some(c => workWords.test(c) || /(?:换成|替换|移到|加上|删除)/.test(c)) ||
      work.some(c => /[?？]|(?:改成刚才|之前那个|照旧|同上|照上次|另一个项目|别的项目)/.test(c)))
    return ask(`「${candidate.title}」具体要改哪一点？我还没有追加工作。`);
  if (hasAttachments && !selected && packet.matter_id !== task.id && packet.matter_id !== taskMatter(task).id)
    return ask("附件要发到哪项工作？请引用目标工作并附上文件，我还没有转发。");
  // Rebuild the handoff even if the proposed ID matches: a correct ID does
  // not authenticate the proposal's cwd, prompt, dependencies or executor.
  // The dispatcher inherits this session's native profile/permissions.
  return { action:"continue", threadId:task.id, matterId:taskMatter(task).id, title:candidate.title, resolved:candidate, scopedAmendment:true, ...(waitFor ? {waitFor} : {}) };
}

export function resolveHandoff(
  raw: NativeHandoff,
  bot: Bot,
  request: string,
  input: string,
  ref: ReplyTarget | undefined,
  route: RoutingContext,
  hasAttachments = false,
  turnCtx?: HandoffTurnContext,
): Decision {
  const p = raw.packet;
  const asksForEvidence = investigateDiscussion.test(input);
  const adopts = adoptPlan.test(input);
  const refersBack = !ref && !hasAttachments && (asksForEvidence || adopts);
  if (p?.action !== "start" && p?.action !== "continue") {
    return { action:"chat", title:"", reply:"没有收到完整的工作请求，未执行。" };
  }
  const authorization=turnCtx?.recipients??analyzeRecipients(bot,input,route,referencedId(ref));
  const named = namedAmendment(input, bot, route, ref, p, hasAttachments, authorization);
  if(authorization.kind==="single"){
    // Never fall back to ordinary provider-selected routing if a literal
    // named recipient could not be authorized by its own validator.
    return named&&(named.action==="chat"||named.action==="continue"&&named.threadId===authorization.target)
      ?named:{action:"chat",title:"",reply:"这项工作当前无法安全对应，暂未派发。请确认目标工作。"};
  }
  if (named) return named;
  const hasDotFields = typeof p.matter_id === "string"
    || typeof p.step_title === "string"
    || typeof p.prompt === "string"
    || typeof p.reply === "string"
    || typeof p.executor_hint === "string"
    || Array.isArray(p.wait_for)
    || typeof p.wait_for === "string";

  const rawWaitIds = Array.isArray(p.wait_for)
    ? p.wait_for.filter((x): x is string => typeof x === "string" && !!x.trim()).map(x => x.trim())
    : typeof p.wait_for === "string" && p.wait_for.trim()
      ? [p.wait_for.trim()]
      : [];
  const allMatters = workMatters(bot.tasks);
  const explicitWaitFor: string[] = [];
  let missingPrerequisite = false;
  for (const rawId of rawWaitIds.slice(0, 6)) {
    const direct = bot.tasks.find(t => t.id === rawId && t.id !== request);
    // The first task and its matter normally share an ID. The ID exposed
    // as matter_id refers to the latest step, even when the root is done.
    const byMatter = allMatters.find(m => m.id === rawId)?.tasks.filter(t => t.id !== request).at(-1);
    const resolvedTask = byMatter ?? direct;
    if (!resolvedTask) {
      missingPrerequisite = true;
      break;
    }
    if (!explicitWaitFor.includes(resolvedTask.id)) explicitWaitFor.push(resolvedTask.id);
  }

  // Check if the model explicitly linked this dispatch to an existing matter in this Bot.
  const rawMatterId = typeof p.matter_id === "string" ? p.matter_id.trim() : "";
  const preference = operationPreference(input);
  const correction = preference && !preference.futureOnly && route.previous?.kind === "task" &&
    ["running", "starting"].includes(route.previous.phase ?? "") && matchesOperation(preference.scope, route.previous.title);
  const userTarget = !ref && !hasAttachments && !explicitWaitFor.length && !route.named
    ? route.repeated ?? (narrowsScope(input) || correction || followUpOnly.test(input) ? route.previous : undefined)
    : undefined;
  const sameWork = userTarget && bot.tasks.find(t => t.id === userTarget.id);
  const sameProject = !sameWork?.project || !p.cwd || (typeof p.cwd === "string" && normPath(p.cwd) === normPath(sameWork.project));
  const candidateId = rawMatterId || (sameProject ? sameWork?.id : undefined);
  const candidateMatter = candidateId && !standalone.test(input)
    ? allMatters.find(m => m.id === candidateId || m.tasks.some(t => t.id === candidateId))
    : undefined;
  const explicitRefId = referencedId(ref);
  // Never transfer a missing or contradictory model reference to whatever
  // happens to be running. Explicit user choices are resolved by the host.
  const unresolved = (): Decision => ({
    action: "chat", title: "", reply: route.choices.length
      ? "我没能对应到原来的工作。你想接着做哪一件？" : "我没找到对应的工作，能给我一个关键词吗？",
    ...(route.choices.length ? { choices: route.choices } : {}),
  });
  const candidateStopped = !!candidateMatter && isStoppedMatter(candidateMatter.tasks);
  const userMatched = !!sameWork && candidateMatter?.id === taskMatter(sameWork).id;
  const explicitlyTargetsStopped = !!candidateMatter && (
    (!!explicitRefId && (candidateMatter.id === explicitRefId || candidateMatter.tasks.some(t => t.id === explicitRefId)))
    || route.matches.some(m => candidateMatter.id === m.id || candidateMatter.tasks.some(t => t.id === m.id))
    || userMatched || (retryStoppedIntent.test(input) && route.previous?.id === candidateMatter.tasks.at(-1)?.id)
  );
  // An explicit retry may add an attempt to the same matter, never revive
  // the cancelled worker. A new topic still drops the old association.
  const rejectedStoppedContinue = candidateStopped && !explicitlyTargetsStopped;
  const matchedMatter = candidateMatter && !rejectedStoppedContinue ? candidateMatter : undefined;

  // If the user didn't explicitly pick a different reference and the model named a valid matter,
  // route cleanly into that matter's latest task.
  const effectiveRoute: RoutingContext = matchedMatter && !explicitRefId
    ? {
        ...route,
        target: {
          kind: "task",
          id: matchedMatter.tasks.at(-1)!.id,
          title: matchedMatter.title,
          phase: matchedMatter.tasks.at(-1)!.phase,
        },
      }
    : route;
  const action = rejectedStoppedContinue ? "start" : matchedMatter || (refersBack && route.previous) ? "continue" : p.action;
  // For a structured new goal the model has already compared the user's
  // request with the live matters. Mentioning a title or a prerequisite
  // cannot silently turn that into a replacement for the running worker.
  const independent = action === "start" && (rejectedStoppedContinue || explicitWaitFor.length > 0
    || [p.title, p.step_title, p.prompt].some(value => typeof value === "string" && value.trim()));
  const result = resolveBotDecision({ action, title: input.slice(0, 56) }, "", input, undefined, ref, effectiveRoute, true,
    { independent, readOnly: asksForEvidence || p.delivery === "answer" });
  if (result.action === "chat") return result;
  // Only real work needs a prerequisite. Don't ask the user to resolve
  // task metadata from a mistaken handoff on a conversational question.
  if (missingPrerequisite) {
    return { action: "chat", title: "", reply: "没有找到要等待的前置任务，能说明一下要等哪一项吗？" };
  }
  if (!explicitRefId && !standalone.test(input) && rawMatterId) {
    if (!candidateMatter) return unresolved();
    if (sameWork && !userMatched) return unresolved();
    const contains = (taskId: string) => candidateMatter.tasks.some(t => t.id === taskId);
    if ((route.named && !route.matches.some(m => contains(m.id))) ||
        ((followUpOnly.test(input) || refersBack) && (!route.previous || !contains(route.previous.id)))) return unresolved();
  }
  if (!ref && !hasAttachments && followUpOnly.test(input) && result.action === "start") {
    // A generated title or prompt cannot supply a missing human goal. The
    // exception is a direct recheck of something discussed before any worker.
    const prior = sources(bot, request).find(source => source.role === "user");
    const grounded = prior && Array.isArray(p.context) &&
      p.context.some(q => typeof q === "string" && q.trim().length > 1 && prior.text.includes(q.trim()));
    if (!grounded) return unresolved();
  }

  if (result.action === "continue" && matchedMatter && !explicitRefId) {
    result.matterId = matchedMatter.id;
  }

  // Attach explicit wait_for prerequisites, or infer them safely when the user explicitly
  // asked to wait for an unfinished task to complete before starting this step.
  if (explicitWaitFor.length) {
    result.waitFor = explicitWaitFor;
  } else if (hasWaitForCompletionIntent(input)) {
    const isUnfinished = (t: Task) => t.id !== request && (active(t) || queued(t) || t.phase === "syncing" || (t.phase === "waiting" && !t.answeredBy));
    const pendingMatters = allMatters
      .map(matter => ({ matter, latestPending: [...matter.tasks].reverse().find(isUnfinished) }))
      .filter((item): item is { matter: (typeof allMatters)[number]; latestPending: Task } => !!item.latestPending);
    const findPendingForTaskId = (taskId?: string): Task | undefined => {
      if (!taskId) return undefined;
      const direct = bot.tasks.find(t => t.id === taskId);
      if (!direct) return undefined;
      if (isUnfinished(direct)) return direct;
      const mId = taskMatter(direct).id;
      return pendingMatters.find(x => x.matter.id === mId)?.latestPending;
    };
    const matchedPending = route.matches
      .map(m => findPendingForTaskId(m.id))
      .filter((t): t is Task => !!t);
    const uniqueIds = (list: Task[]) => [...new Set(list.map(t => t.id))];
    if (result.action === "continue") {
      const targetPending = findPendingForTaskId(result.threadId)
        ?? (result.matterId ? pendingMatters.find(x => x.matter.id === result.matterId)?.latestPending : undefined);
      if (targetPending) {
        result.waitFor = [targetPending.id];
      } else if (matchedPending.length) {
        result.waitFor = uniqueIds(matchedPending);
      } else if (pendingMatters.length === 1) {
        result.waitFor = [pendingMatters[0].latestPending.id];
      }
    } else {
      const refPending = findPendingForTaskId(explicitRefId);
      const prevPending = findPendingForTaskId(route.previous?.id);
      if (matchedPending.length) {
        result.waitFor = uniqueIds(matchedPending);
      } else if (refPending) {
        result.waitFor = [refPending.id];
      } else if (prevPending) {
        result.waitFor = [prevPending.id];
      } else if (pendingMatters.length === 1) {
        result.waitFor = [pendingMatters[0].latestPending.id];
      } else if (pendingMatters.length > 1) {
        return {
          action: "chat",
          title: "",
          reply: "当前有多项正在进行的任务，你想等哪一项完成后再开始？",
          choices: pendingMatters.slice(0, 6).map(({ matter, latestPending }) => ({
            kind: "task" as const,
            id: latestPending.id,
            title: publicText(matter.title).slice(0, 100),
            phase: latestPending.phase,
          })),
        };
      }
    }
  }

  const scope = sources(bot, request, result.action === "continue" ? result.threadId : undefined);
  // Selected user quotes from older pages were already canonicalized on the host.
  if (ref?.kind === "message" && ref.role === "user" && !sensitive(ref.snippet) &&
      (!ref.task || (result.action === "continue" && ref.task === result.threadId))) scope.push({text:ref.snippet, role:"user"});
  const historyTexts = (turnCtx?.historyTexts ?? []).filter(t => t && !sensitive(t));
  const knownCwds = (turnCtx?.knownCwds ?? []).filter(t => t && !sensitive(t));
  const texts = [input, ...scope.map(source => source.text), ...historyTexts, ...knownCwds];
  const textsLower = texts.map(s => s.toLowerCase());
  const ask = (): Decision => ({action:"chat",title:"",reply:"我没能确定你指的是哪一项。能给我一个关键词吗？"});
  const forbidden = bot.lines
    .filter((l, i) => l.preference
      || (l.role === "assistant" && (l.privateContext || bot.lines[i - 1]?.privateContext))
      || l.workUpdate || l.topicTasks?.length
      || (l.task && l.task !== (result.action === "continue" ? result.threadId : undefined))
      || (l.topicTask && l.topicTask !== (result.action === "continue" ? result.threadId : undefined)))
    .map(l => l.text);

  const quotes = (v: unknown, n: number, lenient = false): string[] | undefined => {
    if (v === undefined) return [];
    if (!Array.isArray(v) || v.length > n) return;
    const list: string[] = [];
    for (const q of v) {
      if (typeof q !== "string" || !q.trim() || [...q].length > 240 || sensitive(q) ||
          publicText(q) !== q.trim()) return;
      const quote = q.trim();
      const quoteLower = quote.toLowerCase();
      if (input.toLowerCase().includes(quoteLower)) continue;
      if (ref && ref.kind !== "message" && ref.title.toLowerCase().includes(quoteLower)) continue;
      if (forbidden.some(f => f.includes(quote))) return;
      if (!textsLower.some(s => s.includes(quoteLower))) {
        if (lenient) {
          if (!list.includes(quote)) list.push(quote);
          continue;
        }
        return;
      }
      const clause = [...scope.map(s => s.text), ...historyTexts, ...knownCwds]
        .flatMap(s => s.split(/[。！？；;\n]+/))
        .find(part => part.toLowerCase().includes(quoteLower))?.trim();
      if (!clause || clause.length > 360) {
        if (lenient) {
          if (!list.includes(quote)) list.push(quote);
          continue;
        }
        return;
      }
      if (!list.includes(clause)) list.push(clause);
    }
    return list;
  };

  // Modern Dot tool calls (with prompt/title/step_title/reply/matter_id) and explicit
  // continuations allow paraphrased context & history-grounded notes, while still strictly
  // blocking secrets and forbidden private/other-task data.
  const allowLenient = hasDotFields || (result.action === "continue" && (p.action === "continue" || !!matchedMatter));
  const context = quotes(p.context, 6, allowLenient), acceptance = quotes(p.acceptance, 3, allowLenient);
  if (!context || !acceptance || context.join("\n").length > 1200 || acceptance.join("\n").length > 400) return ask();

  const discussion: string[] = [];
  if (refersBack && result.action === "start") {
    const lastUser = bot.lines.findLast(l => l.role === "user" && l.id !== request && !l.preference);
    const prior = scope.find(s => s.role === "user");
    if (!prior || prior.text !== lastUser?.text.slice(0, 1800) || prior.text.length < 4 ||
        investigateDiscussion.test(prior.text) || adoptPlan.test(prior.text)) return ask();
    result.resolvedRequest = lastUser.id;
    discussion.push("上轮用户原话：" + prior.text.slice(0, 500));
    if (adopts) {
      const suggestion = scope[0]?.role === "assistant" ? scope[0].text : undefined;
      if (!suggestion && !p.prompt) return ask();
      if (suggestion) discussion.push("用户采纳的前文方案：" + suggestion.slice(0, 480));
    }
  }
  const cleanTitle = cleanField(p.title, 56);
  const cleanStepTitle = cleanField(p.step_title, 56);
  const cleanPrompt = cleanField(p.prompt, 2400);
  const cleanReply = cleanField(p.reply, 500);
  const cleanExecutorHint = cleanField(p.executor_hint, 80);

  if (result.action === "start") {
    const staleStoppedTitle = rejectedStoppedContinue && candidateMatter
      && cleanTitle?.toLowerCase() === publicText(candidateMatter.title).trim().toLowerCase();
    const preferredTitle = staleStoppedTitle ? (cleanStepTitle || input.slice(0, 56)) : cleanTitle;
    if (preferredTitle && (hasDotFields || textsLower.some(s => s.includes(preferredTitle.toLowerCase())))) {
      result.title = preferredTitle;
    }
  }
  if (cleanStepTitle) result.stepTitle = cleanStepTitle;
  else if (result.action === "continue" && cleanTitle && cleanTitle !== result.title) result.stepTitle = cleanTitle;
  if (cleanReply) result.reply = cleanReply;
  if (cleanExecutorHint) result.executorHint = cleanExecutorHint;

  if (result.action === "start" && !discussion.length && !context.length && !acceptance.length && !cleanPrompt && !hasAttachments &&
      (/^(?:做|就这么做|按方案来|行|好的?|可以|确认|do (?:it|that)|go ahead|ok(?:ay)?)[。！!. ]*$/i.test(input) ||
       /(?:[这那](?:两|几|个|些|份|组)(?:个|份)?(?:配置)?(?:文件|设置|需求|改动)|\b(?:those|these) (?:two |three )?(?:files|configs|changes)\b)/i.test(input)) &&
      !/[\w-]+\.[a-z][\w-]*/i.test(input)) return ask();

  if (p.delivery === "answer" || asksForEvidence) result.background = true;
  const briefParts = [
    ...discussion,
    ...(cleanPrompt && cleanPrompt !== input.trim() ? [cleanPrompt] : []),
    ...context.filter(c => !cleanPrompt || !cleanPrompt.includes(c)),
  ];
  if (briefParts.length) result.brief = briefParts.join("\n").slice(0, 1200);
  if (acceptance.length) result.acceptance = acceptance.join("\n");

  if (typeof p.cwd === "string" && p.cwd.trim()) {
    const cwd = p.cwd.trim();
    const normCwd = normPath(cwd);
    const knownSet = new Set([
      ...(turnCtx?.knownCwds ?? []),
      ...bot.tasks.map(t => t.project).filter((x): x is string => !!x),
    ].map(normPath));
    const userSources = [input, ...scope.filter(l => l.role === "user").map(l => l.text)];
    const literalMatch = /^(?:[a-z]:[\\/]|\/)/i.test(cwd) && userSources.some(s =>
      s.split(/[\s`"'“”‘’「」，,。；;：]+/).includes(cwd) || [`"${cwd}"`, `「${cwd}」`, `“${cwd}”`, `'${cwd}'`].some(q => s.includes(q)));
    const historyPathMatch = /^(?:[a-z]:[\\/]|\/)/i.test(cwd) && historyTexts.some(t =>
      t.replace(/\\\\/g, "/").replace(/\\/g, "/").toLowerCase().includes(normCwd));
    if (literalMatch || knownSet.has(normCwd) || historyPathMatch) {
      result.cwd = cwd;
    } else if (!hasDotFields && result.action === "start") {
      // Preserve strict fail-closed check for legacy packets with ungrounded unknown cwd.
      return ask();
    }
    // For modern Dot packets, an unrecognized cwd simply falls back to inferWorkCwd instead of rejecting the task.
  }
  return result;
}

// A blocked tool call has no usable answer. Only pass the actual question
// and public context to the text-only retry. The proposed task, executor,
// prerequisites and dispatch acknowledgement must never become evidence.
export async function answerDiscussion(
  bot: Bot, request: string, input: string, topic: string | undefined,
  answer: (context: string) => Promise<string>,
): Promise<string | undefined> {
  if (input.length > 4800 || privateForAutomation(input)) return;
  const task = bot.tasks.find(t => t.id === topic);
  const receipt = task && task.lastReceipt?.phase === task.phase ? task.lastReceipt : undefined;
  const line = bot.lines.find(l => l.id === request);
  const quote = line?.replyTo?.kind === "message" ? line.replyTo : undefined;
  const index = quote ? bot.lines.findIndex(l => l.id === quote.id) : -1;
  const quoted = bot.lines[index];
  const owner = quoted?.role === "assistant" ? bot.lines[index - 1] : quoted;
  const context = sources(bot, request, topic).slice(0, 4).reverse()
    .map(s => ({ role:s.role, text:s.text.slice(0, 300) }));
  const rawDetail = task ? (task.question || receipt?.result || task.attention || "") : "";
  const rawVerification = receipt?.verification || "";
  const focus = task ? {
    title: publicText(task.title).slice(0, 100), phase:task.phase,
    detail: !sensitive(rawDetail) ? publicText(rawDetail).slice(0, 500) : "",
    verification: !sensitive(rawVerification) ? publicText(rawVerification).slice(0, 180) : "",
  } : undefined;
  try {
    const raw = await answer(JSON.stringify({
      input, context, focus,
      quote: quoted && owner && !owner.preference && !owner.privateContext && !quoted.privateContext
        && !quoted.preference && !sensitive(quoted.text) ? publicText(quoted.text).slice(0, 500) : undefined,
      ...(line?.attachmentCount ? { attachmentCount:line.attachmentCount, readable:false } : {}),
    }));
    const text = raw.trim();
    if (!text || sensitive(text) || /nova-action|delegate_work|^\s*(?:\{|\x60{3}json)|^(?:这次|本次)?没有派发工作[。！! ]*$/i.test(text)) return;
    return publicText(text).slice(0, 1600) || undefined;
  } catch { return; }
}

// Reconsider only a proposed new session when a human topic already exists
// or the user's message may just be conversation. The check is tool-free and
// cannot initiate work, choose a thread, add instructions or widen permissions.
export async function checkNewGoal(
  proposed: Decision, bot: Bot, request: string, input: string, route: RoutingContext,
  check: (context: string) => Promise<string>,
): Promise<Decision> {
  if (proposed.action !== "start" || standalone.test(input) ||
      bot.brain?.mode === "lyra") return proposed;
  const previous = route.previous;
  if (!previous && workWords.test(input)) return proposed;
  const task = previous && bot.tasks.find(t => t.id === previous.id && (t.linked || t.phase === "starting" || t.phase === "queued"));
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
  // When the existing ambiguity check would be needed, do not send the
  // user's classified text to an auxiliary model or silently approve work.
  if (privateForAutomation(input)) return ask;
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
