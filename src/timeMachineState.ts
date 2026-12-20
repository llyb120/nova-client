import { createSignal, createStore } from "solid-js";
import { api } from "./ipc";
import { setTimeMachineEditTarget } from "./store";
import type { Item, TimeMachineTimeline } from "./types";

export interface TimeMachinePreviewState {
  items: Item[];
  checkpointId: string;
}

const [previews, setPreviews] = createStore<Record<string, TimeMachinePreviewState | null>>({});
const [timelines, setTimelines] = createStore<Record<string, TimeMachineTimeline | null>>({});
/** 当全局唯一右侧栏展开时，是否展示普通会话的分支时间线（而非工作区文件/Git 面板）。 */
export const [rightDockShowTimeline, setRightDockShowTimeline] = createSignal(false);

const scrollHandlers = new Map<string, {
  scrollToPrompt: (promptIndex: number,itemId?: number) => void;
  returnToNow: () => void;
}>();

export function getTimeMachinePreview(threadId: string | null | undefined): TimeMachinePreviewState | null {
  if (!threadId) return null;
  return previews[threadId] ?? null;
}

export function setTimeMachinePreview(
  threadId: string,
  preview: TimeMachinePreviewState | null,
): void {
  setPreviews(s => { s[threadId] = preview; });
}

export function clearTimeMachinePreview(threadId: string | null | undefined): void {
  if (!threadId) return;
  setTimeMachineEditTarget(null);
  setPreviews(s => { s[threadId] = null; });
}

export function getCachedTimeline(threadId: string | null | undefined): TimeMachineTimeline | null {
  if (!threadId) return null;
  return timelines[threadId] ?? null;
}

export function setCachedTimeline(threadId: string, value: TimeMachineTimeline | null): void {
  if (!threadId) return;
  setTimelines(s => { s[threadId] = value; });
}

export async function refreshTimeMachineTimeline(threadId: string): Promise<TimeMachineTimeline | null> {
  if (!threadId) return null;
  try {
    const value = await api.getTimeMachineTimeline(threadId);
    setTimelines(s => { s[threadId] = value; });
    return value;
  } catch {
    return null;
  }
}

export function registerTimeMachineScrollHandler(
  threadId: string,
  handler: {
    scrollToPrompt: (promptIndex: number,itemId?: number) => void;
    returnToNow: () => void;
  },
): () => void {
  scrollHandlers.set(threadId, handler);
  return () => {
    if (scrollHandlers.get(threadId) === handler) {
      scrollHandlers.delete(threadId);
    }
  };
}

export function scrollTimeMachineToPrompt(threadId: string,promptIndex: number,itemId?: number): void {
  scrollHandlers.get(threadId)?.scrollToPrompt(promptIndex,itemId);
}

export function returnTimeMachineToNow(threadId: string): void {
  clearTimeMachinePreview(threadId);
  scrollHandlers.get(threadId)?.returnToNow();
}
