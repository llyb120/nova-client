import type { PromptImage } from "./types";

export type PromptDraft = {
  text: string;
  images: PromptImage[];
  displayText?: string;
  hiddenContext?: string;
};

type SessionDraft = PromptDraft & { autoSend?: boolean };
type DraftChangeListener = () => void;
let lastPromptDraft: PromptDraft | null = null;
const sessionDrafts = new Map<string | null, SessionDraft>();
const draftChangeListeners = new Set<DraftChangeListener>();

function notifyDraftChange() {
  for (const listener of draftChangeListeners) {
    try {
      listener();
    } catch {
      // ignore listener errors
    }
  }
}

export const terminalDraftKey = (threadId: string) => `term:${threadId}`;
export const hasTerminalDraft = (threadId: string) => sessionDrafts.has(terminalDraftKey(threadId));
export const peekSessionDraft = (threadId: string | null): SessionDraft | null =>
  sessionDrafts.get(threadId) ?? null;
export const hasAutoSendTerminalDraft = (threadId: string): boolean =>
  Boolean(sessionDrafts.get(terminalDraftKey(threadId))?.autoSend);

export function cancelAutoSendTerminalDraft(threadId: string): boolean {
  const key = terminalDraftKey(threadId);
  const draft = sessionDrafts.get(key);
  if (!draft?.autoSend) return false;
  delete draft.autoSend;
  notifyDraftChange();
  return true;
}

export function listAutoSendTerminalDraftThreadIds(): string[] {
  const out: string[] = [];
  for (const [key, draft] of sessionDrafts) {
    if (typeof key === "string" && key.startsWith("term:") && draft.autoSend) {
      const tid = key.slice(5);
      if (tid) out.push(tid);
    }
  }
  return out;
}

export function onSessionDraftChange(listener: DraftChangeListener): () => void {
  draftChangeListeners.add(listener);
  return () => {
    draftChangeListeners.delete(listener);
  };
}

export function saveSessionDraft(
  threadId: string | null,
  text: string,
  images: PromptImage[],
  autoSend = false,
  displayText?: string,
) {
  if (!text && images.length === 0) {
    if (sessionDrafts.delete(threadId)) notifyDraftChange();
    return;
  }
  sessionDrafts.set(threadId, {
    text,
    images: images.map((image) => ({ ...image })),
    ...(autoSend ? { autoSend } : {}),
    ...(displayText ? { displayText } : {}),
  });
  notifyDraftChange();
}

export function takeSessionDraft(threadId: string | null): SessionDraft | null {
  const draft = sessionDrafts.get(threadId) ?? null;
  if (sessionDrafts.delete(threadId)) notifyDraftChange();
  return draft;
}

export function rememberPromptDraft(text: string, images: PromptImage[]) {
  if (!text.trim() && images.length === 0) return;
  lastPromptDraft = {
    text,
    images: images.map((image) => ({ ...image })),
  };
}

export function takePromptDraft(): PromptDraft | null {
  const draft = lastPromptDraft;
  lastPromptDraft = null;
  return draft;
}
