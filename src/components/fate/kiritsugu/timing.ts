export const names = ["魔术师杀手", "固有时制御", "骑士的末路", "圣杯之内", "最后的令咒", "火海之中", "月下的约定"];
export const subtitles = [
  "THE MAGUS KILLER",
  "TIME ALTER",
  "THE GEAS",
  "THE GRAIL",
  "COMMAND SPELL",
  "ONE LIFE",
  "UNDER THE MOON",
];
export const starts = [0, 7.7, 14.8, 24.3, 34, 41.85, 54.6, 67];
export const wipes = [0, 0.29, 0.26, 0.63, 0.34, 0.39, 0];
export const chapterAt = (t: number) =>
  Math.min(
    6,
    starts.findLastIndex((a) => t >= a),
  );
