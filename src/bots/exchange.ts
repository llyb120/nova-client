// The main desktop keeps the original #66 database. These projections are
// deliberately not a serialization of the stored Bot or its prompt.
import type { SessionProfile } from "../newSession";
import type { PromptImage } from "../types";
import {
  abandonFollowUp, forget, normalizeFollowUps, remember, upsertFollowUp,
  type Bot, type BotSettings, type ReplyTarget, type Task,
} from "./conversation.ts";
import { memoryKinds, type Kind } from "./memory.ts";

export type View = Pick<Bot, "id" | "revision" | "name" | "remember" | "allowSubagents" | "profile" | "brain" | "brainThreadId" |
  "matterNotes" | "worker" | "cwd" | "lines" | "tasks" | "selected" | "pending" | "inbox" | "skippedAsks" | "followUps">;
export type LiveStatus = {
  phase?: string;
  preview?: string;
  tools?: string[];
};
export type Entry = Pick<View, "id" | "name">;
export type Change =
  | { kind: "select"; task?: string }
  | { kind: "skip_ask"; line: string; task?: string }
  | { kind: "dismiss_followup"; request: string; task?: never }
  | { kind: "dismiss_followup"; task: string; request?: never }
  | { kind: "remember"; key: string; value: string; options: { kind: Kind; scope: string; expectedVersion?: number; expiresAt?: number } }
  | { kind: "forget"; key: string; scope: string; version: number };
type Scoped = { id: string; revision: number };
export type Action =
  | { kind: "index" }
  | { kind: "read"; id: string; revision?: number }
  | { kind: "prepare_create" }
  | { kind: "cancel_create"; request: string }
  | { kind: "create"; name: string; request: string }
  | (Scoped & { kind: "save"; settings: Pick<BotSettings, "name" | "remember" | "allowSubagents" | "profile" | "brain"> })
  | { kind: "approval"; id: string; task: string }
  | { kind: "respond_approval"; id: string; requestKey: string; optionId: string }
  | { kind: "stop_turn"; id: string }
  | (Scoped & (Change | { kind: "cancel"; task: string } | { kind: "mark_followup"; line: string } | { kind: "remove" }
    | { kind: "send"; text: string; override?: SessionProfile; request: string; images: PromptImage[]; replyTo?: ReplyTarget }
    | { kind: "memory"; search: string; offset: number }
    | { kind: "history" | "tasks"; before: number }));

export const stale = "Bot 已变化，请核对最新内容再操作。";
export function checkRevision(b: Bot, revision: number) {
  if (!Number.isSafeInteger(revision) || revision !== b.revision) throw Error(stale);
}

export function changeBot(b: Bot, action: Change) {
  switch (action.kind) {
    case "select":
      if (action.task && !b.tasks.some(t => t.id === action.task)) throw Error(stale);
      b.selected = action.task;
      return;
    case "skip_ask": {
      if (typeof action.line !== "string" || !action.line) throw Error(stale);
      const entry = b.lines.find(l => l.id === action.line);
      if (entry) {
        if (!entry.askForm) throw Error(stale);
        entry.askForm = { ...entry.askForm, skipped: true };
      } else if (action.task && !b.tasks.some(t => t.id === action.task)) {
        throw Error(stale);
      }
      if (!b.skippedAsks?.includes(action.line)) {
        b.skippedAsks = [...(b.skippedAsks ?? []).slice(-63), action.line];
      }
      if (b.pendingExecutor?.question === action.line) delete b.pendingExecutor;
      const targetId = entry ? entry.task : action.task;
      const task = targetId ? b.tasks.find(t => t.id === targetId) : undefined;
      if (task && task.phase === "waiting" && !task.approval && !task.answeredBy) {
        const latestWaiting = b.lines.findLast(l => l.task === task.id && l.workUpdate === "waiting");
        if (!latestWaiting || latestWaiting.id === action.line) {
          task.questionSkipped = true;
          delete task.followUpDismissed;
          task.updatedAt = Math.max(task.updatedAt ?? 0, Date.now());
        }
      } else if (!targetId) {
        const tracked = b.followUps?.find(f => f.question === action.line || (entry?.askSource && f.request === entry.askSource));
        if (tracked) {
          upsertFollowUp(b, {
            request: tracked.request,
            at: tracked.at,
            reason: "skipped",
            question: action.line,
          });
        } else if (entry?.askSource) {
          const src = b.lines.find(l => l.id === entry.askSource && l.role === "user" && !l.preference);
          if (src) {
            upsertFollowUp(b, {
              request: src.id,
              rawText: src.text,
              at: src.at ?? Date.now(),
              reason: "skipped",
              question: entry.id,
            });
          }
        }
      }
      return;
    }
    case "dismiss_followup": {
      const reqId = typeof action.request === "string" ? action.request.trim() : "";
      const taskId = typeof action.task === "string" ? action.task.trim() : "";
      if (!!reqId === !!taskId) throw Error(stale);
      if (reqId) {
        if (!abandonFollowUp(b, reqId)) throw Error(stale);
        return;
      }
      const targetTask = b.tasks.find(t => t.id === taskId);
      if (!targetTask || targetTask.phase !== "waiting" || !targetTask.questionSkipped || targetTask.answeredBy) {
        throw Error(stale);
      }
      targetTask.followUpDismissed = true;
      return;
    }
    case "remember": {
      const { kind, scope, expiresAt, expectedVersion } = action.options;
      if (!Object.hasOwn(memoryKinds, kind)) throw Error("未知记忆类型");
      remember(b, action.key, action.value, "manual", { kind, scope, expiresAt, expectedVersion });
      return;
    }
    case "forget": forget(b, action.key, action.scope, action.version); return;
    default: throw Error("未知操作");
  }
}

export function matching(b: Pick<Bot, "memory">, filter: string, now: number) {
  const q = filter.trim().toLowerCase();
  return b.memory.filter(m => (!m.expiresAt || m.expiresAt > now) &&
    [m.key, m.value, m.scope, memoryKinds[m.kind]].some(s => s.toLowerCase().includes(q)))
    .sort((a, b) => b.version - a.version);
}

export function memoryPage(b: Bot, search: string, offset: number) {
  if (!Number.isSafeInteger(offset) || offset < 0) throw Error(stale);
  const rows = matching(b, search, Date.now());
  return { items: rows.slice(offset, offset + 20), more: rows.length > offset + 20 };
}

function taskView(task: Task): Task {
  const { dispatchedText, sourceNotes, priorRequests, compoundSources, dependencyResult, chain, queuedSpec, projectReview, ...visible } = task;
  return chain ? { ...visible, chain: { ...chain, next: [] } } : visible;
}

export function page<T>(items: T[], before: number) {
  if (!Number.isSafeInteger(before) || before < 0 || before > items.length) throw Error(stale);
  return items.slice(Math.max(0, before - 32), before);
}

export const botIndex = (bots: Bot[]): Entry[] => bots.map(({id, name}) => ({id, name}));

function linkedTasks(lines: Bot["lines"]) {
  // The root human line remains one bubble. All actual targets in its
  // recorded scope are needed for paired pagination, not merely line.task.
  return new Set(lines.flatMap(l => [l.task,l.topicTask,...(Array.isArray(l.topicTasks) ? l.topicTasks : [])]));
}
export function snapshot(bots: Bot[], id: string, revision?: number) {
  const index = botIndex(bots);
  const b = bots.find(b => b.id === id) ?? bots[0];
  if (!b || (b.id === id && b.revision === revision)) return { index };
  const { name, profile, brain, brainThreadId, matterNotes, worker, cwd, remember, allowSubagents, pending, selected, lines, tasks } = b;
  const recent = page(lines, lines.length);
  const links = linkedTasks(recent);
  const visible = tasks.filter((t, i) => i >= tasks.length - 32 || t.id === selected || links.has(t.id) ||
    ["queued","running","waiting","starting","cancelling","syncing"].includes(t.phase));
  const cleanFollowUps = normalizeFollowUps(b.followUps, tasks);
  const bot: View = { id: b.id, revision: b.revision, name, profile, brain, brainThreadId, matterNotes, worker, cwd, remember,
    ...(allowSubagents ? { allowSubagents: true } : {}),
    ...(b.skippedAsks?.length ? { skippedAsks: b.skippedAsks } : {}),
    ...(cleanFollowUps.length ? { followUps: cleanFollowUps } : {}),
    selected, pending, ...(b.inbox?.length ? { inbox: b.inbox } : {}), lines: recent, tasks: visible.map(taskView) };
  return { index, bot, lineCount: lines.length, taskCursor: Math.max(0, tasks.length - 32) };
}

export function earlier(b: Bot, kind: "tasks" | "history", before: number) {
  const lines = kind === "history" ? page(b.lines, before) : [];
  const links = linkedTasks(lines);
  const tasks: Task[] = kind === "tasks" ? page(b.tasks, before) : b.tasks.filter(t => links.has(t.id));
  return { lines, tasks: tasks.map(taskView) };
}
