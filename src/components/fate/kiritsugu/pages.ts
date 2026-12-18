// Static layouts are loaded only when the reader is opened. The markup is
// generated exclusively from fixed panel coordinates and captions, never a prompt.
import { names } from "./timing";
type Crop = { box?: number[]; fit?: boolean; x?: number; y?: number; z?: number; line?: number; bg?: string };
const parts = [
  [
    "THE MAGUS KILLER",
    ["切嗣衔着烟，望向远处。", "他把一枚起源弹送进枪膛。", "准星之外，他还在想那个愿望。", "他端起了枪。"],
    ["烟还没燃尽，目标就出现了。", "一枚起源弹。", "救下多数人，舍弃少数人。", "「我啊，曾经想成为正义的伙伴。」"],
  ],
  [
    "TIME ALTER",
    ["肯尼斯唤出月灵髓液。", "水银刃沿着长廊追向切嗣。", "切嗣在奔跑中念出咒语。", "他俯身加速，险险掠过刃下。"],
    ["爱因兹贝伦城。肯尼斯展开了月灵髓液。", "身后的石柱，被水银齐齐削断。", "「固有时制御——」", "「二倍速！」"],
  ],
  [
    "THE GEAS",
    [
      "切嗣把自我强制证文递给肯尼斯。",
      "肯尼斯用令咒命令迪卢木多自尽。",
      "迪卢木多惊愕地望向自己的长枪。",
      "长枪落地。迪卢木多在骑士王面前消散。",
    ],
    [
      "切嗣以索拉的性命为筹码，递出自我强制证文。",
      "「以令咒命之。Lancer，自尽吧。」",
      "「主君……？」",
      "迪卢木多没能和骑士王分出胜负。",
    ],
  ],
  [
    "THE GRAIL",
    [
      "圣杯化作爱丽丝菲尔的模样。",
      "她微笑着望向切嗣。",
      "切嗣亲手扼杀了眼前的幻影。",
      "切嗣闭上双眼，一滴泪落下来。",
    ],
    [
      "圣杯借用了爱丽丝菲尔的模样。",
      "「切嗣，和我们一起回家吧。」",
      "他亲手扼杀了眼前的幻影。",
      "「……对不起，爱丽。」",
    ],
  ],
  [
    "COMMAND SPELL",
    ["切嗣举起刻有令咒的右手。", "Saber 惊愕地阻止他。", "第二道命令迫使她举起圣剑。", "剑光贯穿了圣杯。"],
    ["「以令咒命之。Saber，破坏圣杯。」", "「住手，切嗣！」", "「再以令咒命之——」", "「Saber，毁掉圣杯！」"],
  ],
  [
    "ONE LIFE",
    [
      "切嗣走进燃烧的冬木市。",
      "他搬开断木，发现了一只小手。",
      "废墟下的孩子睁开了眼睛。",
      "切嗣握住士郎的手，流着泪笑了。",
    ],
    [
      "「有人吗……还有谁活着吗？」",
      "他听见了。瓦砾下，还有呼吸声。",
      "我睁开眼，看见一个人在哭。",
      "明明是我被救了。可他看起来，比我还要高兴。",
    ],
  ],
  [
    "UNDER THE MOON",
    ["月光下，切嗣与士郎并肩坐在缘侧。", "士郎转头，向父亲许下约定。", "切嗣终于安心地笑了。"],
    ["「我啊，曾经想成为正义的伙伴。」", "「那就由我替你实现吧！」", "「啊……那我就放心了。」"],
  ],
] as const;

export function layout(page: number, frame: number, tall: boolean, prefix: string) {
  let buf = "",
    serial = 0;
  const night = () => page === 6,
    num = (n: number) => String(n).padStart(2, "0");
  const rect = (x: number, y: number, r: number, b: number) => [x, y, r, y, r, b, x, b];
  function source(i: number) {
    if (night()) return i === 0 ? [7, 0, 0, 1672, 941] : [8, 2, i === 1 ? 2 : 630, 1250, 621];
    return [page + 1, i % 2 ? 775 : 7, i > 1 ? 519 : 7, 754, 498];
  }
  function panel(i: number, p: number[], o: Crop = {}) {
    const [img, sx, sy, sw, sh] = source(i),
      xx = p.filter((_, i) => !(i % 2)),
      yy = p.filter((_, i) => i % 2);
    const l = Math.min(...xx),
      r = Math.max(...xx),
      t = Math.min(...yy),
      b = Math.max(...yy);
    const [x, y, w, h] = o.box || [l, t, r - l, b - t],
      scale = (o.fit ? Math.min : Math.max)(w / sw, h / sh) * (o.z || 1);
    const a = x + (w - sw * scale) * (o.x ?? 0.5),
      c = y + (h - sh * scale) * (o.y ?? 0.5);
    const k = prefix + "-cut" + serial++,
      col = night() ? "#627799" : "#0b0b0b",
      ln = o.line ?? (night() ? 1.4 : 5);
    const act = frame < 0 ? "frame" : "zoomed";
    buf +=
      '<g pointer-events="none" aria-hidden="true">' +
      '<defs><clipPath id="' +
      k +
      '"><polygon points="' +
      p +
      '"/></clipPath>' +
      '<clipPath id="' +
      k +
      'a"><rect x="' +
      a +
      '" y="' +
      c +
      '" width="' +
      sw * scale +
      '" height="' +
      sh * scale +
      '"/></clipPath></defs>' +
      '<g clip-path="url(#' +
      k +
      ')"><polygon points="' +
      p +
      '" fill="' +
      (o.bg || (night() ? "#060b17" : "#fff")) +
      '"/>' +
      '<g clip-path="url(#' +
      k +
      'a)"><use href="#' +
      prefix +
      "-i" +
      img +
      '" transform="translate(' +
      (a - sx * scale) +
      " " +
      (c - sy * scale) +
      ") scale(" +
      scale +
      ')" /></g></g>' +
      '</g><polygon points="' +
      p +
      '" class="edge ' +
      act +
      '" stroke="' +
      col +
      '" stroke-linejoin="miter" stroke-width="' +
      ln +
      '" fill="transparent" role="button" tabindex="0" data-frame="' +
      i +
      '" aria-label="' +
      (frame < 0 ? "放大第" + (i + 1) + "格。" : "下一格。") +
      parts[page][1][i] +
      '"/>';
  }
  function text(
    x: number,
    y: number,
    t: string,
    size: number,
    style = "",
    anchor = "start",
    color = "currentColor",
    extra = "",
  ) {
    return (
      '<text class="' +
      style +
      '" x="' +
      x +
      '" y="' +
      y +
      '" font-size="' +
      size +
      '" text-anchor="' +
      anchor +
      '" fill="' +
      color +
      '" ' +
      extra +
      ">" +
      t +
      "</text>"
    );
  }
  function copy(s: string) {
    buf += '<g class="script">' + s + "</g>";
  }
  function stroke(d: string, w = 2, col = "currentColor") {
    return '<path d="' + d + '" stroke-width="' + w + '" fill="none" stroke="' + col + '"/>';
  }
  function narration(x: number, y: number, lines: string[], sz = 25, black = false) {
    const ww = (Math.max(...lines.map((t) => t.length)) + 0.96) * sz,
      hh = (lines.length * 1.43 + 0.6) * sz,
      fore = black ? "white" : "#0c0c0c",
      bg = black ? "#111" : "white";
    copy(
      '<rect x="' +
        x +
        '" y="' +
        y +
        '" width="' +
        ww +
        '" height="' +
        hh +
        '" fill="' +
        bg +
        '" stroke="#111" stroke-width="2.8"/>' +
        lines.map((t, i) => text(x + 0.48 * sz, y + (1.4 + i * 1.43) * sz, t, sz, "", "start", fore)).join(""),
    );
  }
  function bubble(cx: number, cy: number, rx: number, ry: number, lines: string[], tail: number[], sz = 26) {
    const theta = Math.atan2((tail[1] - cy) / ry, (tail[0] - cx) / rx);
    const pt = (u: number) => [cx + Math.cos(u) * rx * 0.91, cy + Math.sin(u) * ry * 0.91].join(" ");
    const tr = "M" + pt(theta - 0.16) + " L" + tail.join(" ") + " L" + pt(theta + 0.16);
    const shape =
      "M" +
      cx +
      " " +
      (cy - ry) +
      " C" +
      [cx + rx * 0.66, cy - ry * 1.02, cx + rx, cy - ry * 0.58, cx + rx, cy] +
      " S" +
      [cx + rx * 0.57, cy + ry * 1.02, cx, cy + ry] +
      " S" +
      [cx - rx * 1.03, cy + ry * 0.6, cx - rx, cy] +
      " S" +
      [cx - rx * 0.6, cy - ry * 1.01, cx, cy - ry] +
      "Z";
    copy(
      '<path d="' +
        shape +
        '" fill="white" stroke="#111" stroke-width="3.2"/><path d="' +
        tr +
        '" fill="white" stroke="#111" stroke-width="3"/>' +
        lines
          .map((line, i) =>
            text(cx, cy + (i - (lines.length - 1) * 0.5) * sz * 1.38 + sz * 0.34, line, sz, "", "middle", "#0e0e0e"),
          )
          .join(""),
    );
  }
  function coverTitle(x: number, y: number, s: number) {
    copy(
      '<g transform="translate(' +
        x +
        " " +
        y +
        ") scale(" +
        s +
        ')">' +
        '<path d="M20 -5L25 8 23 14 41 12 34 19 24 18 21 46 17 18 7 19 0 12 18 14 15 8Z M7 23L15 21 16 29Z M33 23L25 21 24 29Z" fill="currentColor"/>' +
        text(62, 29, "MASTER", 29, "nar", "start", "currentColor", 'letter-spacing="5"') +
        stroke("M193 20h54", 2) +
        text(263, 29, "魔术师杀手", 23, "", "start", "currentColor", 'letter-spacing="4"') +
        text(
          -8,
          184,
          "卫宫切嗣",
          112,
          "ink",
          "start",
          "currentColor",
          'transform="rotate(-4 0 130)" letter-spacing="-7"',
        ) +
        text(7, 235, "EMIYA  KIRITSUGU", 19, "nar", "start", "currentColor", 'letter-spacing="8"') +
        stroke("M8 279H59", 3) +
        text(0, 349, "「我啊，曾经想成为", 31) +
        text(20, 415, "正义的伙伴。", 43, "ink") +
        text(257, 413, "」", 31) +
        "</g>",
    );
  }
  function strip() {
    const name = names[page],
      n = "一二三四五六"[page];
    copy(
      '<path d="M20 4H78V140H20Z" fill="currentColor"/>' +
        [...("第" + n + "幕")].map((c, i) => text(49, 41 + i * 40, c, 26, "", "middle", "white")).join("") +
        [...name].map((c, i) => text(49, 236 + i * 66, c, 62, "ink", "middle")).join("") +
        stroke("M49 581V661", 1.8) +
        text(49, 753, num(page + 1), 47, "print", "middle"),
    );
  }
  function spread() {
    if (page > 0 && page < 6) strip();
    switch (page) {
      case 0:
        panel(0, [1207, 4, 1596, 4, 1596, 250, 1167, 277], { x: 0.44, y: 0.46 });
        panel(1, [1164, 295, 1596, 268, 1596, 516, 1127, 495], { y: 0.47 });
        panel(2, [1124, 513, 1596, 534, 1596, 796, 1079, 796], { y: 0.48 });
        panel(3, [4, 4, 1188, 4, 1060, 796, 4, 796], { box: [278, 4, 821, 792], x: 0 });
        coverTitle(60, 152, 1);
        copy(
          text(1531, 465, "咔", 45, "ink", "middle", "#090909", 'transform="rotate(7 1531 465)"') +
            text(1563, 497, "哒", 33, "ink", "middle", "#090909"),
        );
        break;
      case 1:
        panel(0, [112, 4, 573, 4, 496, 348, 112, 348], { x: 0.16 });
        panel(1, [592, 4, 1206, 4, 1144, 348, 515, 348], { y: 0.56 });
        panel(2, [1225, 4, 1596, 4, 1596, 348, 1163, 348], { x: 0.36 });
        panel(3, rect(112, 366, 1596, 796), { box: [550, 366, 1046, 430], y: 0.86 });
        buf +=
          '<path d="M115 369H677L523 793H115Z" fill="white" pointer-events="none"/><path d="M677 368L521 795L667 368Z" fill="#111" pointer-events="none"/>';
        narration(133, 273, ["爱因兹贝伦城"], 26);
        bubble(1278, 93, 76, 64, ["固有时", "制御——"], [1300, 200], 23);
        copy(
          '<g transform="translate(154 527) rotate(-6)">' +
            text(18, 0, "TIME ALTER", 22, "nar", "start", "#101010", 'letter-spacing="6"') +
            text(-12, 141, "二倍速！", 115, "ink", "start", "#101010", 'letter-spacing="-10"') +
            stroke("M16 185l266 -7 M179 201l150 -5", 3) +
            "</g>",
        );
        break;
      case 2:
        panel(0, rect(112, 4, 846, 412), { y: 0.41 });
        panel(1, rect(864, 4, 1596, 412), { y: 0.39 });
        panel(2, [112, 430, 781, 430, 718, 796, 112, 796], { y: 0.32 });
        panel(3, [800, 430, 1596, 430, 1596, 796, 737, 796], { box: [885, 430, 571, 366], fit: true });
        narration(415, 40, ["以索拉的性命，", "换一纸契约。"], 24);
        bubble(1500, 273, 83, 119, ["以令咒", "命之。", "Lancer，", "自尽吧。"], [1374, 265], 26);
        bubble(653, 539, 81, 68, ["主君", "……？"], [523, 578], 26);
        break;
      case 3:
        panel(0, rect(112, 4, 694, 435), { x: 0.46 });
        panel(1, rect(112, 453, 694, 796), { y: 0.43 });
        panel(2, rect(712, 4, 1596, 522), { y: 0.42 });
        panel(3, rect(712, 540, 1596, 796), { y: 0.82 });
        narration(133, 25, ["圣杯借用了她的模样。"], 23);
        bubble(216, 614, 82, 105, ["切嗣，", "我们", "回家吧。"], [322, 716], 27);
        narration(739, 706, ["……对不起。"], 29, true);
        break;
      case 4:
        panel(0, [112, 4, 754, 4, 679, 370, 112, 370], { x: 0.38 });
        panel(1, [773, 4, 1190, 4, 1115, 370, 698, 370], { x: 0.64, y: 0.42 });
        panel(2, [1209, 4, 1596, 4, 1596, 370, 1134, 370], { x: 0.6, y: 0.08 });
        panel(3, rect(112, 389, 1596, 796), { box: [940, 389, 656, 407], fit: true, x: 1, bg: "#0b0b0b" });
        bubble(613, 232, 78, 103, ["以令咒", "命之。"], [504, 199], 27);
        bubble(804, 275, 66, 71, ["切嗣", "——！"], [901, 240], 27);
        buf +=
          '<path d="M115 392H1114L987 793H115Z" fill="#0b0b0b" pointer-events="none"/><path d="M1114 392L986 793L1107 392Z" fill="#fff" pointer-events="none"/>';
        copy(
          '<g transform="translate(229 521) rotate(-3)">' +
            text(18, 0, "再以令咒命之——", 30, "", "start", "#fff", 'letter-spacing="4"') +
            text(5, 145, "毁掉圣杯！", 132, "ink", "start", "#fff", 'letter-spacing="-6"') +
            "</g>",
        );
        break;
      case 5:
        panel(0, rect(112, 4, 525, 796), { x: 0.51 });
        panel(1, rect(543, 4, 1016, 413), { x: 0.57 });
        panel(2, rect(543, 431, 1016, 796), { x: 0.2 });
        panel(3, rect(1034, 4, 1596, 796), { box: [1034, 4, 562, 593], x: 0.4 });
        narration(132, 27, ["冬木市"], 26);
        copy(text(1092, 676, "明明是我被救了。", 29) + text(1092, 733, "可他看起来，比我还要高兴。", 29));
        break;
      case 6:
        panel(0, rect(1, 2, 953, 601));
        panel(1, rect(979, 2, 1599, 306), { y: 0.53 });
        panel(2, rect(979, 402, 1599, 706), { y: 0.57 });
        copy(
          text(15, 669, "五年后  ·  卫宫邸", 24, "", "start", "#aac2df", 'letter-spacing="5"') +
            text(7, 768, "月下的约定", 83, "ink") +
            text(463, 750, "「我啊，曾经想成为正义的伙伴。」", 27) +
            text(1289, 362, "「那就由我替你实现吧！」", 30, "", "middle") +
            text(1289, 766, "「啊……那我就放心了。」", 30, "", "middle"),
        );
        break;
    }
  }
  function vertical() {
    if (!night() && page > 0) {
      copy(
        text(8, 75, num(page + 1), 59, "print") +
          stroke("M106 23V86", 2) +
          text(138, 78, names[page], 65, "ink") +
          text(788, 74, parts[page][0], 25, "nar", "end", "currentColor", 'letter-spacing="2.5"'),
      );
    }
    switch (page) {
      case 0:
        panel(0, [4, 714, 429, 688, 388, 1014, 4, 1014], { x: 0.38 });
        panel(1, [447, 687, 796, 665, 796, 1014, 406, 1014], { x: 0.52 });
        panel(2, rect(4, 1032, 796, 1316), { y: 0.49 });
        panel(3, [4, 158, 796, 158, 796, 647, 4, 696], { x: 0.36 });
        copy(
          text(12, 40, "MASTER", 33, "nar", "start", "#111", 'letter-spacing="5"') +
            stroke("M158 28H205", 2) +
            text(226, 38, "魔术师杀手", 29) +
            text(3, 140, "卫宫切嗣", 96, "ink", "start", "#111", 'transform="rotate(-3 3 140)"') +
            text(459, 61, "「我啊，曾经想成为", 34) +
            text(483, 120, "正义的伙伴。」", 42, "ink"),
        );
        break;
      case 1:
        panel(0, [4, 121, 393, 121, 333, 459, 4, 459], { x: 0.22 });
        panel(1, [411, 121, 796, 121, 796, 459, 351, 459], { x: 0.52 });
        panel(2, rect(4, 477, 796, 762), { y: 0.48 });
        panel(3, rect(4, 780, 796, 1316), { x: 0.37 });
        narration(29, 374, ["爱因兹贝伦城"], 30);
        bubble(135, 621, 105, 108, ["固有时", "制御——"], [275, 700], 35);
        copy(
          text(
            36,
            928,
            "二倍速！",
            83,
            "ink",
            "start",
            "#101010",
            'paint-order="stroke" stroke="#fff" stroke-width="12" transform="rotate(-9 36 928)"',
          ),
        );
        break;
      case 2:
        panel(0, rect(4, 121, 796, 529), { y: 0.46 });
        panel(1, [4, 547, 460, 547, 401, 891, 4, 891], { x: 0.51 });
        panel(2, [478, 547, 796, 547, 796, 891, 419, 891], { x: 0.31 });
        panel(3, rect(4, 909, 796, 1316), { box: [97, 909, 615, 407], fit: true });
        narration(306, 151, ["以索拉的性命，", "换一纸契约。"], 27);
        narration(19, 811, ["以令咒命之。自尽吧。"], 30, true);
        bubble(713, 826, 63, 54, ["主君？"], [644, 744], 28);
        break;
      case 3:
        panel(0, rect(4, 121, 417, 528), { x: 0.5 });
        panel(1, rect(435, 121, 796, 528), { x: 0.55 });
        panel(2, rect(4, 546, 796, 1018), { y: 0.42 });
        panel(3, rect(4, 1036, 796, 1316), { y: 0.79 });
        narration(22, 141, ["圣杯借用了她的模样。"], 28);
        bubble(119, 711, 91, 119, ["切嗣，", "我们", "回家吧。"], [254, 776], 32);
        narration(25, 1210, ["……对不起。"], 33, true);
        break;
      case 4:
        panel(0, rect(4, 121, 796, 494), { y: 0.41 });
        panel(1, [4, 512, 442, 512, 393, 850, 4, 850], { x: 0.61 });
        panel(2, [460, 512, 796, 512, 796, 850, 411, 850], { x: 0.65 });
        panel(3, rect(4, 868, 796, 1316), { y: 0.51 });
        bubble(666, 312, 100, 118, ["以令咒", "命之。"], [530, 303], 36);
        bubble(95, 753, 68, 72, ["切嗣", "——！"], [195, 723], 30);
        copy(
          text(40, 961, "再以令咒命之——", 29, "", "start", "white") +
            text(26, 1062, "毁掉圣杯！", 83, "ink", "start", "white"),
        );
        break;
      case 5:
        panel(0, rect(4, 121, 796, 470), { y: 0.72 });
        panel(1, rect(4, 488, 410, 809), { x: 0.55 });
        panel(2, rect(428, 488, 796, 809), { x: 0.27 });
        panel(3, rect(4, 827, 796, 1316), { y: 0.61 });
        narration(27, 146, ["冬木市"], 29);
        narration(285, 1173, ["明明是我被救了。", "可他看起来，比我还要高兴。"], 32);
        break;
      case 6:
        panel(0, rect(1, 139, 799, 624));
        panel(1, rect(1, 777, 536, 1031));
        panel(2, rect(260, 1052, 799, 1319));
        copy(
          text(12, 91, "月下的约定", 78, "ink") +
            text(778, 86, "五年后 · 卫宫邸", 30, "", "end", "#aac2df") +
            text(400, 711, "「我啊，曾经想成为正义的伙伴。」", 36, "", "middle") +
            text(568, 893, "那就由我", 36) +
            text(568, 955, "替你实现吧！", 36) +
            text(17, 1168, "啊……那我就", 35) +
            text(17, 1228, "放心了。", 35),
        );
        break;
    }
  }
  function solo(tall: boolean) {
    const w = tall ? 800 : 1600,
      h = tall ? 1320 : 800;
    const [, a, b, sw, sh] = source(frame),
      ratio = sw / sh;
    const imageH = Math.min(tall ? 740 : 667, (w - 10) / ratio),
      imageW = imageH * ratio;
    const x = (w - imageW) / 2,
      y = (h - imageH) / 2 - (tall ? 25 : 43);
    panel(frame, rect(x, y, x + imageW, y + imageH), { line: night() ? 2 : 4 });
    const sentence = parts[page][2][frame];
    if (tall) {
      copy(text(w * 0.5, y - 105, names[page], 70, "ink", "middle"));
      const lines = sentence.length > 18 ? sentence.replace(/([，。])(.{6,})$/, "$1|$2").split("|") : [sentence];
      copy(
        lines
          .map((s, i) => text(w / 2, y + imageH + 100 + i * 69, s, Math.min(40, 744 / s.length), "", "middle"))
          .join(""),
      );
    } else {
      copy(text(w / 2, 748, sentence, 36, "", "middle"));
    }
  }

  if (frame >= 0) solo(tall);
  else if (tall) vertical();
  else spread();
  return buf;
}
