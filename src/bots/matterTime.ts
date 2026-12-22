const pad2 = (n: number) => String(n).padStart(2, "0");

const toDate = (value: Date | number) => (value instanceof Date ? value : new Date(value));

export function isSameCalendarDay(a: Date, b: Date): boolean {
  return a.getFullYear() === b.getFullYear()
    && a.getMonth() === b.getMonth()
    && a.getDate() === b.getDate();
}

export function matterDateBucket(at: number, now: Date | number = Date.now()): "今天" | "昨天" | "更早" {
  if (!Number.isFinite(at) || at <= 0) return "更早";
  const target = new Date(at);
  const ref = toDate(now);
  if (isSameCalendarDay(target, ref)) return "今天";
  const yesterday = new Date(ref);
  yesterday.setDate(ref.getDate() - 1);
  if (isSameCalendarDay(target, yesterday)) return "昨天";
  return "更早";
}

export function formatClockOnly(at: number): string {
  const d = new Date(at);
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

export function formatMatterTime(at: number, now: Date | number = Date.now()): string {
  if (!Number.isFinite(at) || at <= 0) return "";
  const d = new Date(at);
  const ref = toDate(now);
  const hhmm = formatClockOnly(at);
  if (isSameCalendarDay(d, ref)) return hhmm;
  const yesterday = new Date(ref);
  yesterday.setDate(ref.getDate() - 1);
  if (isSameCalendarDay(d, yesterday)) return `昨天 ${hhmm}`;
  if (d.getFullYear() === ref.getFullYear()) return `${d.getMonth() + 1}月${d.getDate()}日`;
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
}

export function formatMatterFullTime(at: number): string {
  if (!Number.isFinite(at) || at <= 0) return "";
  const d = new Date(at);
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${formatClockOnly(at)}`;
}

export function formatTimelineTime(at: number, now: Date | number = Date.now()): string {
  if (!Number.isFinite(at) || at <= 0) return "";
  const d = new Date(at);
  const ref = toDate(now);
  const hhmm = formatClockOnly(at);
  if (isSameCalendarDay(d, ref)) return hhmm;
  const yesterday = new Date(ref);
  yesterday.setDate(ref.getDate() - 1);
  if (isSameCalendarDay(d, yesterday)) return `昨天 ${hhmm}`;
  if (d.getFullYear() === ref.getFullYear()) return `${d.getMonth() + 1}月${d.getDate()}日 ${hhmm}`;
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${hhmm}`;
}
