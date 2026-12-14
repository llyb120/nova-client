export const chapters = [
  [
    "caliburn",
    "王选",
    "选定之剑",
    "Caliburn",
    "晨光里，少女握住石中的选王之剑",
    "「拔出那把剑，你就不再是人了。」\n\n少女迟疑了片刻。\n她在想，那样一来，\n是不是就再也不会有人哭泣了。\n\n于是，她拔出了剑。",
  ],
  [
    "camelot",
    "圆桌",
    "圆桌的空席",
    "Camelot",
    "卡美洛，王独自望向圆桌旁的空席",
    "「亚瑟王不懂人心。」\n\n那天，王没有开口挽留。\n只是后来，每逢众人举杯，\n在那一片快活的笑声里，\n\n她总会先望向那张空椅子。",
  ],
  [
    "camlann",
    "卡姆兰",
    "亚瑟王之死",
    "Camlann",
    "卡姆兰的夕阳下，王独自倚靠在树下",
    "原来，日落是这样漫长的事。\n\n自从拔出那把剑，\n她总在天黑以前赶往下一处战场。\n\n直到今天，才得以坐在树下，\n看完了一个黄昏。",
  ],
  [
    "excalibur",
    "还剑",
    "最后的敕命",
    "Excalibur",
    "暮色中的湖畔，王将圣剑递向湖光",
    "「将这把剑，归还给湖水吧。」\n\n那是王所下的，最后一道命令。\n可是在脚步声远去以前，\n她又轻轻地添了一句。\n\n「……回来以后，讲给我听。」",
  ],
  [
    "avalon",
    "阿瓦隆",
    "遥远的理想乡",
    "Last Episode",
    "阿瓦隆的花海里，长发披散的少女含泪微笑",
    "想说的话，明明有那么多。\n\n可那个人越走越近，\n漫长得近乎永恒的岁月，\n竟只够她轻轻地吸一口气。\n\n「欢迎回来，士郎。」",
  ],
].map(([key, short, name, latin, alt, poem]) => ({ key, short, name, latin, alt, poem }));
export const archerPoem =
  "「喂，前方可是地狱啊。」\n\n风大得连眼睛也睁不开。\n只消低一低头，\n那抹红色就会消失在视野里。\n\n——再一步。别让他一个人走。";
export const crops = [85, 43, 72, 58, 82],
  bylines = [19, 29, 24, 28, 33];
export const faces = ["82% 4%", "87% 17%", "78% 9%", "78% 14%", "69% 21%"];
export const lights = [
  [1002, 814],
  [190, 90],
  [513, 620],
  [535, 587],
  [606, 564],
];

export const paintings = [
  new URL("../../assets/fate/caliburn.webp", import.meta.url).href,
  new URL("../../assets/fate/camelot.webp", import.meta.url).href,
  new URL("../../assets/fate/camlann.webp", import.meta.url).href,
  new URL("../../assets/fate/excalibur.webp", import.meta.url).href,
  new URL("../../assets/fate/avalon.webp", import.meta.url).href,
  new URL("../../assets/fate/archer.webp", import.meta.url).href,
];
