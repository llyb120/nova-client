/** 界面皮肤标识。新增皮肤在此统一注册，供 store / UI / 终端 / 看板复用。 */
export type ThemePref =
  | "ink-dark"
  | "ink-light"
  | "rainbow"
  | "gujian-dark"
  | "gujian-light"
  | "nanyuan-dark"
  | "nanyuan-light"
  | "zhaolie-dark"
  | "zhaolie-light";

export interface ThemeMeta {
  id: ThemePref;
  mode: "light" | "dark";
  title: string;
  subtitle: string;
  eyebrow: string;
  shortLabel: string;
  badgeTag?: string;
}

export interface ThemeSubgroup {
  id: string;
  title: string;
  quote: string;
  tone: "gujian" | "nanyuan";
  themeIds: readonly ThemePref[];
}

export interface ThemeSeries {
  id: "classic" | "xuandi" | "zhaolie";
  badge: string;
  title: string;
  note: string;
  columns: 2 | 3;
  themeIds?: readonly ThemePref[];
  subgroups?: readonly ThemeSubgroup[];
}

export const THEMES: readonly ThemeMeta[] = [
  {
    id: "ink-light",
    mode: "light",
    title: "浅色 · 工程图纸",
    subtitle: "浅纸蓝墨 · 清晰精密",
    eyebrow: "BLUEPRINT · 工程图纸",
    shortLabel: "工程图纸",
    badgeTag: "浅",
  },
  {
    id: "ink-dark",
    mode: "dark",
    title: "深色 · 星座图",
    subtitle: "深穹星野 · 静谧聚焦",
    eyebrow: "CELESTIAL · 星座观测",
    shortLabel: "星座图",
    badgeTag: "深 · 动态",
  },
  {
    id: "rainbow",
    mode: "light",
    title: "炫彩 · 彩虹光谱",
    subtitle: "冷霜棱镜 · 清透护眼",
    eyebrow: "PRISM · 彩虹光谱",
    shortLabel: "彩虹光谱",
    badgeTag: "浅",
  },
  {
    id: "gujian-dark",
    mode: "dark",
    title: "故剑 · 玄漆错金",
    subtitle: "未央玄夜 · 诏求故剑",
    eyebrow: "GUJIAN · 故剑情深",
    shortLabel: "故剑玄漆",
    badgeTag: "深",
  },
  {
    id: "gujian-light",
    mode: "light",
    title: "故剑 · 缣帛素诏",
    subtitle: "汉简白描 · 流金篆烟",
    eyebrow: "GUJIAN · 缣帛素诏",
    shortLabel: "故剑素诏",
    badgeTag: "浅 · 动态",
  },
  {
    id: "nanyuan-dark",
    mode: "dark",
    title: "南园 · 霜月青松",
    subtitle: "杜南明月 · 遗爱长存",
    eyebrow: "NANYUAN · 南园遗爱",
    shortLabel: "南园霜月",
    badgeTag: "深",
  },
  {
    id: "nanyuan-light",
    mode: "light",
    title: "南园 · 烟雨少陵",
    subtitle: "素绢海棠 · 烟雨落花",
    eyebrow: "NANYUAN · 烟雨少陵",
    shortLabel: "南园烟雨",
    badgeTag: "浅 · 动态",
  },
  {
    id: "zhaolie-dark",
    mode: "dark",
    title: "昭烈 · 烈火玄曜",
    subtitle: "玄墨星火 · 逆光双股剑",
    eyebrow: "ZHAOLIE · 烈火玄曜",
    shortLabel: "烈火玄曜",
    badgeTag: "深 · 动态",
  },
  {
    id: "zhaolie-light",
    mode: "light",
    title: "昭烈 · 晨曦昭明",
    subtitle: "晨曦光束 · 柔雾诗境",
    eyebrow: "ZHAOLIE · 晨曦昭明",
    shortLabel: "晨曦昭明",
    badgeTag: "浅 · 动态",
  },
] as const;

/** 设置 → 外观：按主题系列分组展示，汉宣帝组内按「故剑情深 / 南园遗爱」子标题分行。 */
export const THEME_SERIES: readonly ThemeSeries[] = [
  {
    id: "classic",
    badge: "经典",
    title: "经典基础",
    note: "工程蓝图 · 动态星座 · 彩虹光谱",
    columns: 3,
    themeIds: ["ink-light", "ink-dark", "rainbow"],
  },
  {
    id: "xuandi",
    badge: "西汉",
    title: "汉宣帝",
    note: "双翼淡雅国画卷轴 · 故剑与南园合璧",
    columns: 2,
    subgroups: [
      {
        id: "gujian",
        title: "故剑情深",
        quote: "微时故剑，不以新易",
        tone: "gujian",
        themeIds: ["gujian-dark", "gujian-light"],
      },
      {
        id: "nanyuan",
        title: "南园遗爱",
        quote: "杜南明月，遗爱长存",
        tone: "nanyuan",
        themeIds: ["nanyuan-dark", "nanyuan-light"],
      },
    ],
  },
  {
    id: "zhaolie",
    badge: "季汉",
    title: "汉昭烈帝",
    note: "其德昭昭，其志烈烈 · 实时 Canvas 动态光影",
    columns: 2,
    themeIds: ["zhaolie-dark", "zhaolie-light"],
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

export function isZhaolieTheme(theme: string | undefined | null): boolean {
  return theme === "zhaolie-dark" || theme === "zhaolie-light";
}

export function nextTheme(current: ThemePref): ThemePref {
  const index = THEMES.findIndex((item) => item.id === current);
  return THEMES[(index >= 0 ? index + 1 : 0) % THEMES.length].id;
}
