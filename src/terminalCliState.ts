import { createSignal } from "solid-js";

const [terminalCliBusyThreads, setTerminalCliBusyThreads] = createSignal<Set<string>>(new Set());

export function isRunningTerminalCliPhase(phase: string | null | undefined): boolean {
  return phase === "working" || phase === "tool_use" || phase === "reviewing";
}

/**
 * 同步后端汇报的受管 CLI 实时阶段到跨视图共享信号。
 * 即使 TerminalSessionView 尚未挂载或 refreshThreads 尚未返回，也能阻止队列向正在执行中的 CLI 误发下一条。
 */
export function setTerminalCliPhase(threadId: string | null | undefined, phase: string | null | undefined): void {
  if (!threadId) return;
  const busy = isRunningTerminalCliPhase(phase);
  setTerminalCliBusyThreads((ids) => {
    const has = ids.has(threadId);
    if (has === busy) return ids;
    const next = new Set(ids);
    if (busy) next.add(threadId);
    else next.delete(threadId);
    return next;
  });
}

export function clearTerminalCliPhase(threadId: string | null | undefined): void {
  if (!threadId) return;
  setTerminalCliBusyThreads((ids) => {
    if (!ids.has(threadId)) return ids;
    const next = new Set(ids);
    next.delete(threadId);
    return next;
  });
}

export function isTerminalCliPhaseBusy(threadId: string | null | undefined): boolean {
  if (!threadId) return false;
  return terminalCliBusyThreads().has(threadId);
}
