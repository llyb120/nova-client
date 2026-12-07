/** 界面皮肤标识。新增皮肤在此统一注册，供 store / UI / 终端 / 看板复用。 */
export type ThemePref = "ink-dark" | "ink-light" | "rainbow";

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

export function nextTheme(current: ThemePref): ThemePref {
  const index = THEMES.findIndex((item) => item.id === current);
  return THEMES[(index >= 0 ? index + 1 : 0) % THEMES.length].id;
}
