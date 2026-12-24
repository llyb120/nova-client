import { TERMINAL_ATTACHMENT_SEPARATOR } from "../agyTerminalPrompt.ts";
import type { AgyTurn, AgyUserPrompt, TerminalCliRuntimeState } from "../types";
import { missingRecord, type Task, type WorkStatus } from "./conversation.ts";

// Match the text actually sent to the PTY (sanitize_terminal_prompt_text),
// including the form recorded after a native paste or a fallback file upload.
const normalize = (s: string) => s.replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g, "").replace(/\s+/g, " ").trim();

export function matchingTerminalTurn(turns: readonly (AgyTurn | AgyUserPrompt)[], after: number, expected?: string) {
  // An ordinary CLI send can prepend the session brief and append a list
  // of file paths. Never compare against the assistant output or tool logs.
  const goal = expected && normalize(expected);
  return turns.findIndex((t, i) => {
    if (i < after || !goal) return false;
    const text = ("prompt" in t ? t.prompt : t.text).replace(/\r\n?/g, "\n").trim();
    const matches = (payload: string) => {
      const prompt = normalize(payload);
      if (prompt.endsWith(goal)) return true;
      // Strip only terminal image placeholders, never arbitrary extra text.
      return prompt.replace(/(?:\s*\[(?:图片|Image #\d+)\])+$/i, "").endsWith(goal);
    };
    if (matches(text)) return true;
    const at = text.lastIndexOf(TERMINAL_ATTACHMENT_SEPARATOR);
    return at >= 0 && matches(text.slice(0, at)) &&
      text.slice(at + TERMINAL_ATTACHMENT_SEPARATOR.length).split("\n").every(line => line.startsWith("- "));
  });
}

// Old builds stopped observing a CLI when the idle event preceded transcript
// persistence. Only that diagnostic is eligible for a read-only repair.
export function missingTerminalReceipt(task: Task) {
  if ((task.phase !== "interrupted" && task.phase !== "corrected") || !task.terminal || task.terminal === "command" ||
      !task.linked || task.supersededBy || !task.dispatchedText) return false;
  const update = task.updates?.at(-1);
  return update?.stage === "corrected" || missingRecord(update?.stage, update?.text);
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
  const response = turn?.responses?.findLast(r => r.text.trim());
  const answer = turn?.response?.trim() || response?.text.trim();
  const toolsAfterAnswer = response && turn.processItems?.some(item =>
    item.itemType === "tool" && item.stepIndex > response.stepIndex);
  // A reclaimed PTY has no live phase. Only trust a final worker receipt,
  // not a progress message, for the exact input in the persisted transcript.
  const finalReceipt = answer && /^(?:[-*#]+\s*)?(?:结果|结论|失败|待补充)(?:\*\*)?[：:]/m.test(answer);
  const archived = phase == null && !receipt.running && (tab === "exited" ||
    (!tab && (task.phase === "syncing" || task.phase === "interrupted" || task.phase === "corrected")));
  const userCancelled = tab !== "starting" && !busy && (
    ((phase === "idle" || tab === "exited") && (task.phase === "cancelling" || !!live?.turnCancelled))
    || (manuallyCancelled && !answer && (phase === "idle" || tab === "exited" || (phase == null && tab === "running")))
  );
  if (turn && !last) {
    result.running = false;
    // A subsequent manual prompt can reach history before the transcript
    // for this turn is complete. Neither its phase nor its text is ours.
    if (answer && !toolsAfterAnswer) result.report = { id: index + 1, reason: "end_turn", answer };
  } else if (userCancelled) {
    result.running = false;
    result.report = { id: Math.max(task.after + 1, index + 1), answer: "", reason: "cancelled" };
  } else if (pending || phase === "reviewing") {
    result.attention = "需在会话确认";
    result.running = true;
  } else if (phase === "error" || tab === "error") {
    result.running = false;
    result.report = { id: task.after + 1, answer: "失败：终端启动或执行出错，请查看工作会话。", reason: "error" };
  } else if (answer && !toolsAfterAnswer && !busy && tab !== "starting" && (phase === "idle" || (archived && finalReceipt))) {
    // applyReport extracts the final result and verification after redaction.
    result.report = { id: index + 1, reason: "end_turn", answer };
  } else if (tab === "exited") {
    result.running = false;
    result.report = { id: task.after + 1, answer: "", reason: "aborted" };
  }
  return result;
}
