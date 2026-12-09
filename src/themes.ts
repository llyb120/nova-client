/** 界面皮肤标识。新增皮肤在此统一注册，供 store / UI / 终端 / 看板复用。 */
export type ThemePref =
  | "ink-dark"
  | "ink-light"
  | "rainbow"
  | "gujian-dark"
  | "gujian-light"
  | "nanyuan-dark"
  | "nanyuan-light";

export interface ThemeMeta {
  id: ThemePref;
  mode: "light" | "dark";
  title: string;
  subtitle: string;
  eyebrow: string;
  shortLabel: string;
}

export const THEMES: readonly ThemeMeta[] = [
  {
    id: "ink-light",
    mode: "light",
    title: "浅色 · 工程图纸",
    subtitle: "浅纸蓝墨 · 清晰精密",
    eyebrow: "BLUEPRINT · 工程图纸",
    shortLabel: "工程图纸",
  },
  {
    id: "ink-dark",
    mode: "dark",
    title: "深色 · 星座图",
    subtitle: "深穹星野 · 静谧聚焦",
    eyebrow: "CELESTIAL · 星座观测",
    shortLabel: "星座图",
  },
  {
    id: "rainbow",
    mode: "light",
    title: "炫彩 · 彩虹光谱",
    subtitle: "冷霜棱镜 · 清透护眼",
    eyebrow: "PRISM · 彩虹光谱",
    shortLabel: "彩虹光谱",
  },
  {
    id: "gujian-dark",
    mode: "dark",
    title: "故剑 · 玄漆错金",
    subtitle: "未央玄夜 · 诏求故剑",
    eyebrow: "GUJIAN · 故剑情深",
    shortLabel: "故剑玄漆",
  },
  {
    id: "gujian-light",
    mode: "light",
    title: "故剑 · 缣帛素诏",
    subtitle: "汉简白描 · 荆钗双鱼",
    eyebrow: "GUJIAN · 缣帛素诏",
    shortLabel: "故剑素诏",
  },
  {
    id: "nanyuan-dark",
    mode: "dark",
    title: "南园 · 霜月青松",
    subtitle: "杜南明月 · 遗爱长存",
    eyebrow: "NANYUAN · 南园遗爱",
    shortLabel: "南园霜月",
  },
  {
    id: "nanyuan-light",
    mode: "light",
    title: "南园 · 烟雨少陵",
    subtitle: "素绢海棠 · 玉璧远岚",
    eyebrow: "NANYUAN · 烟雨少陵",
    shortLabel: "南园烟雨",
  },
] as const;

const DEFAULT_THEME_META = THEMES[1]; // ink-dark

export function isThemePref(v: unknown): v is ThemePref {
  return typeof v === "string" && THEMES.some((item) => item.id === v);
}

export function getThemeMeta(theme: string | undefined | null): ThemeMeta {
  return THEMES.find((item) => item.id === theme) ?? DEFAULT_THEME_META;
}

export function isLightTheme(theme: string | undefined | null): boolean {
  return getThemeMeta(theme).mode === "light";
}

export function isGujianTheme(theme: string | undefined | null): boolean {
  return theme === "gujian-dark" || theme === "gujian-light";
}

export function isNanyuanTheme(theme: string | undefined | null): boolean {
  return theme === "nanyuan-dark" || theme === "nanyuan-light";
}

export function nextTheme(current: ThemePref): ThemePref {
  const index = THEMES.findIndex((item) => item.id === current);
  return THEMES[(index >= 0 ? index + 1 : 0) % THEMES.length].id;
}
