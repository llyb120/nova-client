import { missingRecord, phases, workUpdate, type Bot, type Task } from "./conversation.ts";
import { isScratchLikePath, namedProjects, normPath } from "./executorInference.ts";
import { projectRuleKey, remember } from "./memory.ts";
import { publicText, sensitive } from "./privacy.ts";
import { matchingTerminalTurn } from "./terminalStatus.ts";
import type { AgyUserPrompt } from "../types";

export type Followup = { text: string; at: number };
export type ReviewEvidence = { cwd: string; terminal: boolean; prompts: Followup[] };
type Correction = { path: string; at: number };

export function reviewable(task: Task) {
  return !!task.linked && !task.adopted && !task.supersededBy && !task.unconfirmedInput && task.terminal !== "command"
    && !!task.project && !!task.dispatchedText && !isScratchLikePath(task.project)
    && ["interrupted", "syncing", "corrected", "done", "failed", "cancelled"].includes(task.phase);
}

export function terminalFollowups(task: Task, prompts: AgyUserPrompt[]): Followup[] {
  // A consumed receipt moves the cursor one beyond the submitted turn.
  const consumed = !!task.lastReceipt || task.phase === "cancelled";
  const index = matchingTerminalTurn(prompts, consumed ? Math.max(0, task.after - 1) : task.after, task.dispatchedText);
  if (index < 0) return [];
  return prompts.slice(index + 1, index + 5).map(t => ({ text: t.text.trim(), at: t.timestamp }));
}

const safe = (s: string) => s.length <= 320 && !/[\r\n<>\u0060]/.test(s) && !sensitive(s) && publicText(s) === s;
const wrong = /(?:项目|仓库|目录|工程|工作区)(?:选|找|弄|看|搞|用)?(?:错|不对)|(?:选|找|弄|看|搞|用)错了?(?:项目|仓库|目录|工程|工作区)|wrong (?:project|repo|directory)/i;
const correction = /^(?:请|麻烦你?)?\s*(?:你|这个(?:功能|需求|任务)?|这|项目|仓库|目录|工程|工作区)?\s*(?:应(?:该|当)?(?:是|在|为|用|去)|(?:切换?|换|改|转|回)(?:到|成|为|去)|改用|属于|是在|在|去|是|switch to |should be )/i;
const incidental = /[?？“”「」"]|不要|别用|不用|不应该|不该|可能|是否|如果|举例|比如|参考|顺便|另[一外]|对比|临时|这次|本次|忽略|授权|审批|举个例子|例如|他说|她说|instead of|don't|maybe/i;

// Accept an affirmative human correction only. Cwd changes alone may have
// come from a tool. A project name alone may refer to an unrelated request.
export function projectCorrection(task: Task, evidence: ReviewEvidence, projects: readonly string[]): Correction | undefined {
  if (!reviewable(task)) return;
  const known = new Map(projects.filter(p => p && !isScratchLikePath(p) && safe(p)).map(p => [normPath(p), p]));
  const initial = normPath(task.project);
  const actual = normPath(evidence.cwd);
  const moved = initial !== actual && known.has(actual);
  let result: Correction | undefined;
  let previousWrong = false;
  for (const prompt of evidence.prompts.slice(0, 4)) {
    const text = prompt.text.trim();
    const prior = previousWrong;
    previousWrong = false;
    if (!text || !safe(text) || incidental.test(text)) continue;
    previousWrong = wrong.test(text);
    const explicit = prior || previousWrong || /不是|不对|选错|搞错|我说的是|我指的是|^这(?:个)?是.+的(?:需求|功能)?$/.test(text);
    const clauses = text.replace(/不是([^，,。是]{1,60})是/, "不是$1，是").split(/[，,。！!；;]/).map(s => s.trim()).filter(Boolean);
    const positive = clauses.filter(c => !/不是|不在|不属于/.test(c) && !wrong.test(c));
    const target = positive.filter(c => explicit || (correction.test(c) &&
      (moved || /(?:切换?|换|改|转|回)(?:到|成|为|去)|属于|应该|^(?:这个|这)是.*(?:项目|仓库)|里(?:做|改|实现)|switch to|should be/i.test(c))));
    if (!target.length && !(moved && previousWrong && clauses.length === 1 && !/不是|不在|不属于/.test(text))) continue;
    const choices = target.length ? namedProjects(target.join(" "), [...known.keys()]) : [actual];
    const chosen = choices.length === 1 ? choices[0] : moved && choices.includes(actual) ? actual : undefined;
    if (!chosen || (moved && chosen !== actual)) continue;
    const at = prompt.at > 0 ? prompt.at : task.started;
    result = chosen === initial ? undefined : { path: known.get(chosen)!, at };
  }
  if (result && (task.projectReview?.request !== task.request || result.at > task.projectReview.at)) return result;
}

// A tool-free model may select a verbatim feature name, never a directory,
// instruction or arbitrary memory. Fall back to the narrower full title.
export function reviewScope(title: string, proposal: string, projects: readonly string[]) {
  if (!safe(title)) return;
  const phrase = proposal.trim();
  if (phrase && !title.includes(phrase)) return;
  const scope = phrase || title.replace(/^(?:修复|优化|调整|增加|新增|实现|检查|查看|查询|统计|排查)\s*/, "");
  if (scope.length < 4 || scope.length > 32 || !/^[\p{L}\p{N} _.-]+$/u.test(scope) ||
      /未提交|提交量|代码量|工作区|今日|今天|所有|当前|查询|统计|^项目|^仓库|^功能|^修复|^问题|^(?:消息|页面|界面|代码|项目|仓库|版本|任务|按钮|样式|内容|列表|显示|预览|左右|切换|折叠|滚动|优化|检查)+$/.test(scope)
      || namedProjects(scope, projects).length) return;
  return scope;
}

export function applyProjectCorrection(bot: Bot, task: Task, change: Correction, scope?: string) {
  if (!bot.remember || !reviewable(task) || (task.projectReview?.request === task.request && task.projectReview.at >= change.at)) return false;
  task.projectReview = { request: task.request, at: change.at };
  if (scope) {
    const old = bot.memory.find(m => m.key === projectRuleKey && m.scope.toLowerCase() === scope.toLowerCase());
    if (!old || (old.source?.startsWith("work:") && Number(old.source.slice(5)) < change.at)) {
      try {
        if (remember(bot, projectRuleKey, change.path, "work:" + change.at, { scope, kind: "fact", automatic: true })) {
          task.projectReview.scope = scope;
        }
      } catch { /* The memory book rejects private or unsafe values. */ }
    }
  }
  // Corrections do not complete a job, undo a cancellation or restart a worker.
  const last = task.updates?.at(-1);
  if (task.phase !== "syncing" && task.phase !== "corrected" && !(task.phase === "interrupted" && missingRecord(last?.stage, last?.text))) return true;
  const notice = bot.lines.findLast(l => l.task === task.id && (l.at ?? task.started) >= task.started &&
    (l.workUpdate === "corrected" || missingRecord(l.workUpdate, l.text)));
  const name = change.path.replace(/[\\/]+$/, "").split(/[\\/]/).pop();
  const note = task.projectReview.scope ? "已记住「" + scope + "」属于「" + name + "」项目。" : "工作会话已指定「" + name + "」。";
  const text = task.title + " · " + phases.corrected + "\n" + note + "尚未确认最终结果。";
  const replace = task.phase !== "syncing";
  task.phase = "corrected";
  bot.stoppedNotices = bot.stoppedNotices?.filter(n => n.id !== task.id);
  if (last?.stage === "interrupted" || last?.stage === "corrected") task.updates?.pop();
  workUpdate(bot, task, "corrected", text);
  if (replace || notice) bot.lines.pop();
  if (notice) Object.assign(notice, { workUpdate: "corrected", text });
  return true;
}
