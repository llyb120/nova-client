import { exclusiveNumberForToken } from "./exclusiveIdentity";

const FATE_THEMES = [
  "fate-saber", "fate-archer", "fate-gilgamesh", "fate-assassin", "fate-lancer", "fate-kiritsugu",
  "fate-jeanne", "fate-jeanne-alter",
] as const;
export type FateTheme = (typeof FATE_THEMES)[number];
export const JEANNE_DUEL_LABEL = "Ruler/Avenger";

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
  | "zhaolie-light"
  | "nyanko-light"
  | "nyanko-dark"
  | "kid-dark"
  | "haibara-light"
  | FateTheme
  | "shinjuku"
  | SteinsTheme;

export const STEINS_TITLES = {
  "steins-alpha": { subject: "牧濑红莉栖", movement: "莫扎特" },
  "steins-beta": { subject: "比屋定真帆", movement: "萨列里" },
  "steins-gate": { subject: "命运石之门", movement: "二重奏" },
} as const;
export type SteinsTheme = keyof typeof STEINS_TITLES;

export interface ThemeMeta {
  id: ThemePref;
  mode: "light" | "dark";
  title: string;
  eyebrow: string;
  shortLabel: string;
}

export interface ThemeSeries {
  id: "classic" | "xuandi" | "zhaolie" | "natsume" | "conan" | "steins" | "fate" | "shinjuku";
  title: string;
  note: string;
  themeIds: readonly ThemePref[];
  hiddenTheme?: ThemePref;
}

function steinsMeta(id: SteinsTheme, mode: ThemeMeta["mode"], eyebrow: string, shortLabel: string): ThemeMeta {
  const { subject, movement } = STEINS_TITLES[id];
  return { id, mode, title: `${subject} · ${movement}`, eyebrow, shortLabel };
}

export const THEMES: readonly ThemeMeta[] = [
  {
    id: "ink-light",
    mode: "light",
    title: "浅色 · 工程图纸",
    eyebrow: "BLUEPRINT · 工程图纸",
    shortLabel: "工程图纸",
  },
  {
    id: "ink-dark",
    mode: "dark",
    title: "深色 · 星座图",
    eyebrow: "CELESTIAL · 星座观测",
    shortLabel: "星座图",
  },
  {
    id: "rainbow",
    mode: "light",
    title: "炫彩 · 彩虹光谱",
    eyebrow: "PRISM · 彩虹光谱",
    shortLabel: "彩虹光谱",
  },
  {
    id: "gujian-dark",
    mode: "dark",
    title: "故剑 · 玄漆错金",
    eyebrow: "GUJIAN · 故剑情深",
    shortLabel: "故剑玄漆",
  },
  {
    id: "gujian-light",
    mode: "light",
    title: "故剑 · 缣帛素诏",
    eyebrow: "GUJIAN · 缣帛素诏",
    shortLabel: "故剑素诏",
  },
  {
    id: "nanyuan-dark",
    mode: "dark",
    title: "南园 · 霜月青松",
    eyebrow: "NANYUAN · 南园遗爱",
    shortLabel: "南园霜月",
  },
  {
    id: "nanyuan-light",
    mode: "light",
    title: "南园 · 烟雨少陵",
    eyebrow: "NANYUAN · 烟雨少陵",
    shortLabel: "南园烟雨",
  },
  {
    id: "zhaolie-dark",
    mode: "dark",
    title: "昭烈 · 烈火玄曜",
    eyebrow: "ZHAOLIE · 烈火玄曜",
    shortLabel: "烈火玄曜",
  },
  {
    id: "zhaolie-light",
    mode: "light",
    title: "昭烈 · 晨曦昭明",
    eyebrow: "ZHAOLIE · 晨曦昭明",
    shortLabel: "晨曦昭明",
  },
  {
    id: "nyanko-light",
    mode: "light",
    title: "友人帐 · 晴日老师",
    eyebrow: "NATSUME · 晴日老师",
    shortLabel: "晴日老师",
  },
  {
    id: "nyanko-dark",
    mode: "dark",
    title: "友人帐 · 妖狐大斑",
    eyebrow: "MADARA · 妖狐大斑",
    shortLabel: "妖狐大斑",
  },
  {
    id: "kid-dark",
    mode: "dark",
    title: "基德 · 月下の奇術師",
    eyebrow: "KID 1412 · 月下の奇術師",
    shortLabel: "月下の奇術師",
  },
  {
    id: "haibara-light",
    mode: "light",
    title: "灰原哀 · 霁雪初晴",
    eyebrow: "SHERRY · 霁雪初晴",
    shortLabel: "霁雪初晴",
  },
  steinsMeta("steins-alpha", "light", "KURISU MAKISE", "α 世界线"),
  steinsMeta("steins-beta", "dark", "MAHO HIYAJO", "β 世界线"),
  steinsMeta("steins-gate", "dark", "STEINS GATE", "二重奏"),
  { id: "fate-saber", mode: "light", title: "Saber · 遥远的理想乡", eyebrow: "AVALON", shortLabel: "Saber" },
  { id: "fate-archer", mode: "dark", title: "Archer · 无限剑制", eyebrow: "UNLIMITED BLADE WORKS", shortLabel: "Archer" },
  { id: "fate-gilgamesh", mode: "dark", title: "Archer · 吉尔伽美什", eyebrow: "GILGAMESH", shortLabel: "Archer" },
  { id: "fate-assassin", mode: "dark", title: "Assassin · 佐佐木小次郎", eyebrow: "SASAKI KOJIRO", shortLabel: "Assassin" },
  { id: "fate-lancer", mode: "dark", title: "Lancer · 库丘林", eyebrow: "GÁE BOLG", shortLabel: "Lancer" },
  { id: "fate-kiritsugu", mode: "dark", title: "Master · 卫宫切嗣", eyebrow: "EMIYA KIRITSUGU", shortLabel: "Master" },
  { id: "fate-jeanne", mode: "light", title: "Ruler · 贞德", eyebrow: "JEANNE D’ARC", shortLabel: "贞德" },
  { id: "fate-jeanne-alter", mode: "dark", title: "Avenger · 黑贞德", eyebrow: "JEANNE D’ARC ALTER", shortLabel: "黑贞德" },
  { id: "shinjuku", mode: "dark", title: "算力回战 · 新宿决战", eyebrow: "SHINJUKU", shortLabel: "算力回战" },
];

/** 首页展示 themeIds。系列内的特殊切换（变动率仪、双贞德明暗）不再单列。 */
export const THEME_SERIES: readonly ThemeSeries[] = [
  {
    id: "classic",
    title: "经典基础",
    note: "工程图纸 · 星座图 · 彩虹光谱",
    themeIds: ["ink-light", "ink-dark", "rainbow"],
  },
  {
    id: "xuandi",
    title: "汉宣帝",
    note: "故剑情深 · 南园遗爱",
    themeIds: ["gujian-dark", "gujian-light", "nanyuan-dark", "nanyuan-light"],
  },
  {
    id: "zhaolie",
    title: "汉昭烈帝",
    note: "烈火玄曜 · 晨曦昭明",
    themeIds: ["zhaolie-dark", "zhaolie-light"],
  },
  {
    id: "natsume",
    title: "夏目友人帐",
    note: "晴日老师 · 妖狐大斑",
    themeIds: ["nyanko-light", "nyanko-dark"],
  },
  {
    id: "conan",
    title: "名侦探柯南",
    note: "怪盗基德 · 灰原哀",
    themeIds: ["kid-dark", "haibara-light"],
  },
  {
    id: "steins",
    title: "命运石之门 0",
    note: "未完成的二重奏",
    themeIds: ["steins-alpha", "steins-beta"],
    hiddenTheme: "steins-gate",
  },
  {
    id: "fate",
    title: "Fate/stay night",
    note: "Saber · 双 Archer · Assassin · Lancer · Master · 双贞德",
    themeIds: FATE_THEMES.filter(id => id !== "fate-jeanne-alter"),
    hiddenTheme: "fate-jeanne-alter",
  },
  {
    id: "shinjuku",
    title: "算力回战",
    note: "新宿决战 · 随模型切换",
    themeIds: ["shinjuku"],
  },
];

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

export function isNyankoTheme(theme: string | undefined | null): boolean {
  return theme === "nyanko-light" || theme === "nyanko-dark";
}

export function isConanTheme(theme: string | undefined | null): boolean {
  return theme === "kid-dark" || theme === "haibara-light";
}

/** 《夏目友人帐》大老师主题仅对专属编号 No.000 与 No.004 开放可见与切换。 */
const NYANKO_ALLOWED_NUMBERS = new Set(["000", "004"]);

export function canAccessTheme(theme: ThemePref, relayToken?: string | null): boolean {
  if (!isNyankoTheme(theme)) return true;
  const num = exclusiveNumberForToken(relayToken ?? "");
  return Boolean(num && NYANKO_ALLOWED_NUMBERS.has(num));
}

export function isFateTheme(theme: ThemePref): theme is FateTheme {
  return FATE_THEMES.some(id => id === theme);
}

export function isSteinsTheme(theme: ThemePref): theme is SteinsTheme {
  return theme in STEINS_TITLES;
}

export function seriesForTheme(theme: ThemePref): ThemeSeries {
  return THEME_SERIES.find(series => series.themeIds.includes(theme) || series.hiddenTheme === theme)!;
}

export function visibleThemeSeries(relayToken?: string | null): readonly ThemeSeries[] {
  return THEME_SERIES.filter(series => series.themeIds.some(id => canAccessTheme(id, relayToken)));
}
