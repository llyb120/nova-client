import { chapterAt, starts } from "./timing";

export const KIRITSUGU_STORAGE_KEY = "fd:fate:kiritsugu";
export const rates: readonly number[] = [1, 1.25, 1.5, 2, 0.75];

export interface KiritsuguPrefs {
  book: boolean;
  play: boolean;
  time: number;
  frame: number;
  letters: boolean;
  rate: number;
  saved: number;
  resumeMain: boolean;
  savedFrame: number;
}

export const isFinishedAt = (t: number) => starts[t >= starts[6] ? 7 : 6] - t <= 0.0015;

const clampTime = (value: unknown, max: number, fallback = 0) =>
  typeof value === "number" && Number.isFinite(value)
    ? Math.min(max - 0.001, Math.max(0, value))
    : fallback;

const clampFrame = (value: unknown, limit: number) =>
  typeof value === "number" && Number.isInteger(value) && value >= -1 && value < limit ? value : -1;

export function normalizeKiritsuguPrefs(raw: unknown): KiritsuguPrefs | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const record = raw as Record<string, unknown>;
  const book = typeof record.book === "boolean" ? record.book : false;
  const time = clampTime(record.time, starts[7], 0);
  const page = chapterAt(time);
  const finished = isFinishedAt(time);
  const play = !book && !finished && (typeof record.play === "boolean" ? record.play : true);
  const frame = book ? clampFrame(record.frame, page === 6 ? 3 : 4) : -1;
  const letters = typeof record.letters === "boolean" ? record.letters : true;
  const rate =
    typeof record.rate === "number" && (rates as readonly number[]).includes(record.rate) ? record.rate : 1;
  const saved = clampTime(record.saved, starts[6], 0);
  const resumeMain = typeof record.resumeMain === "boolean" ? record.resumeMain : false;
  const savedFrame = clampFrame(record.savedFrame, 4);
  return { book, play, time, frame, letters, rate, saved, resumeMain, savedFrame };
}

export function readKiritsuguPrefs(): KiritsuguPrefs | null {
  if (typeof localStorage === "undefined") return null;
  try {
    const raw = localStorage.getItem(KIRITSUGU_STORAGE_KEY);
    return raw ? normalizeKiritsuguPrefs(JSON.parse(raw)) : null;
  } catch {
    return null;
  }
}

export function writeKiritsuguPrefs(prefs: KiritsuguPrefs) {
  if (typeof localStorage === "undefined") return;
  const normalized = normalizeKiritsuguPrefs(prefs);
  if (!normalized) return;
  try {
    localStorage.setItem(KIRITSUGU_STORAGE_KEY, JSON.stringify(normalized));
  } catch {
    /* WebView 存储受限时保留当前会话内存态，不阻断交互。 */
  }
}
