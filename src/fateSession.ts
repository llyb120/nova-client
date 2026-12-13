// One draw per new session. No repeats, with stationary probabilities
// 22 : 22 : 22 : 22 : 12 (0.88 × 3/22 = 0.12).
export function drawChapter(previous: number | null, random = Math.random): number {
  if (previous !== 4 && random() < (previous === null ? 0.12 : 3 / 22)) return 4;
  const choices = [0, 1, 2, 3].filter((index) => index !== previous);
  return choices[Math.floor(random() * choices.length)];
}

const key = (id: string) => "fd:fate:chapter:" + id;

// Bind the submitted draft, not the currently visible page when IPC resolves.
export function rememberChapter(id: string, chapter: number) {
  try {
    localStorage.setItem(key(id), String(chapter));
  } catch {
    /* A full WebView cache must never block creating a thread. */
  }
}

export function chapterForThread(id: string): number {
  try {
    const value = localStorage.getItem(key(id));
    if (value && /^[0-4]$/.test(value)) return Number(value);
  } catch {
    /* Older or remote sessions also have a stable local illustration. */
  }
  let hash = 2166136261;
  for (let i = 0; i < id.length; i++) hash = Math.imul(hash ^ id.charCodeAt(i), 16777619);
  return Math.floor(((hash >>> 0) % 100) / 22);
}
