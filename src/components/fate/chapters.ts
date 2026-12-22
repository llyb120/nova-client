import { isFateTheme, type FateTheme, type ThemePref } from "../../themes";

const chapters = ([
  [
    "caliburn",
    new URL("../../assets/fate/caliburn.webp", import.meta.url).href,
    85, 19, "82% 4%",
    "选定之剑",
    "Caliburn",
    "晨光里，少女握住石中的选王之剑",
    "「拔出那把剑，你就不再是人了。」\n\n少女迟疑了片刻。\n她在想，那样一来，\n是不是就再也不会有人哭泣了。\n\n于是，她拔出了剑。",
  ],
  [
    "camelot",
    new URL("../../assets/fate/camelot.webp", import.meta.url).href,
    43, 29, "87% 17%",
    "圆桌的空席",
    "Camelot",
    "卡美洛，王独自望向圆桌旁的空席",
    "「亚瑟王不懂人心。」\n\n那天，王没有开口挽留。\n只是后来，每逢众人举杯，\n在那一片快活的笑声里，\n\n她总会先望向那张空椅子。",
  ],
  [
    "camlann",
    new URL("../../assets/fate/camlann.webp", import.meta.url).href,
    72, 24, "78% 9%",
    "亚瑟王之死",
    "Camlann",
    "卡姆兰的夕阳下，王独自倚靠在树下",
    "原来，日落是这样漫长的事。\n\n自从拔出那把剑，\n她总在天黑以前赶往下一处战场。\n\n直到今天，才得以坐在树下，\n看完了一个黄昏。",
  ],
  [
    "excalibur",
    new URL("../../assets/fate/excalibur.webp", import.meta.url).href,
    58, 28, "78% 14%",
    "最后的敕命",
    "Excalibur",
    "暮色中的湖畔，王将圣剑递向湖光",
    "「将这把剑，归还给湖水吧。」\n\n那是王所下的，最后一道命令。\n可是在脚步声远去以前，\n她又轻轻地添了一句。\n\n「……回来以后，讲给我听。」",
  ],
  [
    "avalon",
    new URL("../../assets/fate/avalon.webp", import.meta.url).href,
    82, 33, "69% 21%",
    "遥远的理想乡",
    "Last Episode",
    "阿瓦隆的花海里，长发披散的少女含泪微笑",
    "想说的话，明明有那么多。\n\n可那个人越走越近，\n漫长得近乎永恒的岁月，\n竟只够她轻轻地吸一口气。\n\n「欢迎回来，士郎。」",
  ],
] as const).map(([key, art, crop, byline, face, name, latin, alt, poem], chapter) => ({
  key, art, crop, byline, face, name, latin, alt, poem, chapter, role: "Saber",
}));

// 固定角色与 Saber 的五幕独立，首页、会话页和回复头像共用同一个场景。
const fixedScenes = {
  "fate-jeanne": {
    key: "jeanne", role: "Ruler", name: "贞德", latin: "Jeanne d’Arc",
    art: new URL("../../assets/fate/jeanne/day.webp", import.meta.url).href,
    portrait: new URL("../../assets/fate/jeanne/prayer.webp", import.meta.url).href,
    crop: 50, byline: 19, face: "52% 5%",
    alt: "贞德高举圣旗，金色穹顶将黑贞德压退至断崖", poem: "吾主在此",
  },
  "fate-jeanne-alter": {
    key: "jeanne-alter", role: "Avenger", name: "黑贞德", latin: "Jeanne d’Arc Alter",
    art: new URL("../../assets/fate/jeanne/night.webp", import.meta.url).href,
    portrait: new URL("../../assets/fate/jeanne/wrath.webp", import.meta.url).href,
    crop: 50, byline: 13, face: "38% 0%",
    alt: "黑贞德立于血月之下，黑枪撕裂穹顶，贞德跪地撑住圣旗", poem: "咆哮吧，吾之愤怒",
  },
  "fate-kiritsugu": {
    key: "kiritsugu", role: "Master", name: "卫宫切嗣", latin: "Emiya Kiritsugu",
    art: new URL("../../assets/fate/kiritsugu/killer.webp", import.meta.url).href,
    crop: 77, byline: 71, face: "86% 84%",
    alt: "魔术师杀手，卫宫切嗣", poem: "",
  },
  "fate-archer": {
    key: "archer", role: "Archer", name: "无限剑制", latin: "Emiya",
    art: new URL("../../assets/fate/archer.webp", import.meta.url).href,
    crop: 83, byline: 6, face: "75% 0%",
    alt: "无限剑制，迎风而立的红色背影",
    poem: "「喂，前方可是地狱啊。」\n\n风大得连眼睛也睁不开。\n只消低一低头，\n那抹红色就会消失在视野里。\n\n——再一步。别让他一个人走。",
  },
  "fate-gilgamesh": {
    key: "gilgamesh", role: "Archer", name: "吉尔伽美什", latin: "Gilgamesh",
    art: new URL("../../assets/fate/gilgamesh.webp", import.meta.url).href,
    crop: 70, byline: 22, face: "73% 8%",
    alt: "吉尔伽美什身披黄金甲，俯瞰王座下的众生",
    poem: "谁来承认　谁来允许\n又有谁来背负罪恶\n\n王来承认　王来允许\n王来背负整个世界",
  },
  "fate-assassin": {
    key: "assassin", role: "Assassin", name: "佐佐木小次郎", latin: "Sasaki Kojirō",
    art: new URL("../../assets/fate/assassin.webp", import.meta.url).href,
    crop: 62, byline: 17, face: "82% 0%",
    alt: "双燕掠过明月，佐佐木小次郎立于山门前，刀锋向上",
    // UBW 第七集，小次郎谈及燕返。
    poem: "一念通神\n\n「没什么了不起的。\n只是一时兴起，\n想斩下飞燕罢了。」",
  },
  "fate-lancer": {
    key: "lancer", role: "Lancer", name: "库丘林", latin: "Cú Chulainn",
    art: new URL("../../assets/fate/lancer.webp", import.meta.url).href,
    crop: 50, byline: 28, face: "81% 17%",
    alt: "暴雨中的库丘林俯身蓄势，赤色魔力环绕整杆长枪",
    poem: "刺穿死棘之枪\n\n这种事我已经习惯了。\n因为所谓的英雄啊，\n总是会死在不合情理的命令之下。",
  },
} as const satisfies Record<Exclude<FateTheme, "fate-saber">, object>;

export function fateScene(theme: ThemePref, chapter: number | null) {
  if (isFateTheme(theme) && theme !== "fate-saber") return fixedScenes[theme];
  return chapters[chapter ?? 0] ?? chapters[0];
}

export type FateScene = ReturnType<typeof fateScene>;

export const lights = [
  [1002, 814],
  [190, 90],
  [513, 620],
  [535, 587],
  [606, 564],
];
