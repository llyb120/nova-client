import type { AgyTurn, TerminalCliRuntimeState } from "../types";
import type { Task, WorkStatus } from "./conversation";

// Turn numbers are local to this terminal. The stored cursor and matching
// prompt keep an unrelated manual turn from completing the Bot's request.
export function projectTerminal(
  receipt: WorkStatus, turns: AgyTurn[], live: TerminalCliRuntimeState | null,
  tab: string | undefined, task: Task, expected?: string,
): WorkStatus {
  const result = { ...receipt, cursor: turns.length };
  result.report = null;
  const phase = live?.phase;
  const normalize = (s: string) => s.replace(/\s+/g, " ").trim();
  const index = turns.findIndex((t, i) => i >= task.after && !!expected && normalize(t.prompt).endsWith(normalize(expected)));
  const turn = turns[index];
  const last = index === turns.length - 1;
  const pending = turn?.asks?.some(a => a.status === "pending");
  const busy = phase === "working" || phase === "tool_use" || phase === "reviewing" || !!live?.coordinatorBusy;
  result.confirmed = turn?.model || turn?.responses?.at(-1)?.model || (last && turn ? live?.modelLabel ?? undefined : undefined);
  result.running = busy || tab === "starting";
  if (pending || phase === "reviewing") {
    result.attention = "需在会话确认";
    result.running = true;
  } else if (phase === "error" || tab === "error") {
    result.running = false;
    result.report = { id: task.after + 1, answer: "失败：终端启动或执行出错，请查看工作会话。", reason: "error" };
  } else if (task.phase === "cancelling" && !busy && (phase === "idle" || tab === "exited")) {
    result.report = { id: task.after + 1, answer: "", reason: "cancelled" };
  } else if (turn && (!last || phase === "idle") && !busy) {
    const answer = turn.response?.trim() || turn.responses?.at(-1)?.text.trim();
    if (answer) result.report = { id: index + 1, reason: "end_turn", answer: answer.slice(0, 2400) };
  }
  return result;
}
