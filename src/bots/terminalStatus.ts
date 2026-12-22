import { TERMINAL_ATTACHMENT_SEPARATOR } from "../agyTerminalPrompt.ts";
import type { AgyTurn, TerminalCliRuntimeState } from "../types";
import type { Task, WorkStatus } from "./conversation";

export function matchingTerminalTurn(turns: AgyTurn[], after: number, expected?: string) {
  const normalize = (s: string) => s.replace(/\s+/g, " ").trim();
  // An ordinary CLI send can prepend the session brief and append a list
  // of file paths. Never compare against the assistant output or tool logs.
  const goal = expected && normalize(expected);
  return turns.findIndex((t, i) => {
    if (i < after || !goal) return false;
    const text = t.prompt.replace(/\r\n/g, "\n").trim();
    if (normalize(text).endsWith(goal)) return true;
    const at = text.lastIndexOf(TERMINAL_ATTACHMENT_SEPARATOR);
    return at >= 0 && normalize(text.slice(0, at)).endsWith(goal) &&
      text.slice(at + TERMINAL_ATTACHMENT_SEPARATOR.length).split("\n").every(line => line.startsWith("- "));
  });
}

// Turn numbers are local to this terminal. The stored cursor and matching
// prompt keep an unrelated manual turn from completing the Bot's request.
export function projectTerminal(
  receipt: WorkStatus, turns: AgyTurn[], live: TerminalCliRuntimeState | null,
  tab: string | undefined, task: Pick<Task, "after" | "phase">, expected?: string,
  manuallyCancelled = false,
): WorkStatus {
  const result = { ...receipt, cursor: turns.length };
  result.report = null;
  const phase = live?.phase;
  const index = matchingTerminalTurn(turns, task.after, expected);
  const turn = turns[index];
  const last = index === turns.length - 1;
  const pending = turn?.asks?.some(a => a.status === "pending");
  const busy = phase === "working" || phase === "tool_use" || phase === "reviewing" || !!live?.coordinatorBusy;
  result.confirmed = turn?.model || turn?.responses?.at(-1)?.model || (last && turn ? live?.modelLabel ?? undefined : undefined);
  result.running = busy || tab === "starting";
  // A newer manual turn owns the current phase, approvals and cancellation.
  // Only the matched turn can supply this task's answer.
  const answer = turn?.response?.trim() || turn?.responses?.at(-1)?.text.trim();
  const userCancelled = tab !== "starting" && !busy && (
    ((phase === "idle" || tab === "exited") && (task.phase === "cancelling" || !!live?.turnCancelled))
    || (manuallyCancelled && !answer && (phase === "idle" || tab === "exited" || (phase == null && tab === "running")))
  );
  if (turn && !last) {
    result.running = false;
    result.report = { id: index + 1, reason: answer ? "end_turn" : "aborted", answer: answer ?? "" };
  } else if (userCancelled) {
    result.running = false;
    result.report = { id: Math.max(task.after + 1, index + 1), answer: "", reason: "cancelled" };
  } else if (pending || phase === "reviewing") {
    result.attention = "需在会话确认";
    result.running = true;
  } else if (phase === "error" || tab === "error") {
    result.running = false;
    result.report = { id: task.after + 1, answer: "失败：终端启动或执行出错，请查看工作会话。", reason: "error" };
  } else if (answer && phase === "idle" && !busy) {
    // applyReport extracts the final result and verification after redaction.
    result.report = { id: index + 1, reason: "end_turn", answer };
  } else if (tab === "exited") {
    result.running = false;
    result.report = { id: task.after + 1, answer: "", reason: "aborted" };
  }
  return result;
}
