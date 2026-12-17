import { teams, type Team } from "./teams";

// 拾陆版逐格曝光时长（毫秒）。保留每组的蓄力、出招、命中和收势，不做匀速重采样。
// prettier-ignore
const exposures = [
  // DeepSeek
  [260, 97, 79, 110, 97, 73, 76, 145, 75, 70, 74, 98, 75, 77, 74, 91, 162, 90, 81, 148, 90, 86, 78, 124, 78, 76, 96, 116, 74, 87, 125, 320],
  // Claude
  [186, 110, 91, 122, 90, 84, 91, 153, 92, 103, 102, 112, 84, 84, 89, 94, 140, 95, 75, 128, 144, 92, 80, 115, 78, 77, 90, 118, 84, 93, 120, 340],
  // GPT
  [178, 95, 90, 110, 91, 106, 80, 94, 105, 100, 142, 124, 78, 86, 84, 82, 140, 88, 80, 139, 110, 90, 80, 165, 74, 71, 89, 130, 92, 76, 133, 330],
  // Qwen
  [166, 108, 116, 128, 106, 119, 97, 94, 114, 92, 114, 115, 90, 86, 88, 80, 139, 96, 106, 130, 132, 99, 93, 168, 79, 76, 91, 127, 76, 95, 135, 342],
  // MiniMax
  [171, 98, 93, 118, 102, 84, 119, 108, 84, 87, 90, 97, 107, 80, 77, 72, 127, 80, 74, 143, 137, 108, 84, 122, 76, 89, 79, 126, 77, 90, 129, 319],
  // Gemini
  [183, 114, 98, 117, 94, 96, 121, 93, 95, 91, 151, 94, 89, 87, 86, 80, 142, 95, 78, 127, 141, 84, 85, 142, 88, 83, 73, 136, 80, 93, 143, 340],
].map(row => { let at=0;return [0,...row.map(ms=>at+=ms/1000)] });

const W = 900,
  H = 600,
  X = W / 2;
const { sin, cos, PI } = Math;
const rand = (i: number) => {
  const n = Math.sin(74.113 * i + 7.2) * 16427.5;
  return n - Math.floor(n);
};
// 粒子的起点、方向和速度只由序号决定，六组共用，逐帧只更新位置和亮度。
const motes = Array.from({ length: 65 }, (_, index) => {
  const i = index + 1;
  return { i, q: rand(i + 588), x0: rand(13 * i) * W, y0: rand(i + 10) * 730 };
});
const rays = Array.from({ length: 68 }, (_, i) => {
  const angle = rand(i) * 2 * PI;
  return { i, vel: rand(i * 4 + 90), phase: rand(i * 11), dx: cos(angle), dy: sin(angle) };
});
const clamp = (v: number) => Math.min(1, Math.max(0, v));
const ease = (v: number) => {
  const x = clamp(v);
  return x * x * (3 - 2 * x);
};
const lerp = (a: number, b: number, t: number) => a + (b - a) * t;
const eyes = [
  [[426, 58.5, 12, 7, -0.36]],
  [
    [572.5, 106.6, 10, 5, -0.59],
    [598, 88.7, 16, 6, -0.52],
  ],
  [
    [485.5, 134, 12, 5, -0.47],
    [509.9, 110.6, 17, 6, -0.64],
  ],
  [
    [484.3, 106.1, 8, 6, -0.36],
    [500.4, 94.1, 11, 6, -0.49],
  ],
  [],
  [
    [597.7, 157.2, 7, 7, -0.56],
    [616.5, 141.3, 14, 9, -0.53],
  ],
];

const locks = [
  [470, 48, 570, 151, 648, -61, 698, 66, "#a7deff"],
  [654, 109, 750, 169, 749, 28, 821, 85, "#ffd89c"],
  [555, 177, 658, 165, 613, 333, 762, 242, "#ffe6ff"],
  [527, 93, 602, 169, 682, 36, 729, 148, "#8294b0"],
  [519, 77, 559, 69, 539, 109, 529, 127, "#ffd785"],
  [653, 119, 774, 183, 708, 229, 834, 203, "#f9ceff"],
] as const;

type Surface = HTMLCanvasElement | OffscreenCanvas;
type Context = CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D;
type ImageSource = HTMLImageElement | ImageBitmap;

// 待机只重绘透明特效层。聊天栏使用小画布，出招时才切回原版画幅。
export function createPainter(
  team: Team,
  base: Surface,
  overlay: Surface,
  compact: boolean,
) {
  const k = teams.indexOf(team),
    tone = team.tone;
  const B = base.getContext("2d", { willReadFrequently: true })!,
    fx = overlay.getContext("2d", { willReadFrequently: true })!;
  let C = fx;
  let held: Context | undefined;
  let cellIndex = -1;
  function size(ctx: Context, w: number, quality: ImageSmoothingQuality) {
    const cv = ctx.canvas;
    if (cv.width !== w || cv.height !== w / 1.5) {
      cv.width = w;
      cv.height = w / 1.5;
    }
    ctx.setTransform(w / W, 0, 0, cv.height / H, 0, 0);
    ctx.imageSmoothingQuality = quality;
  }
  size(fx, compact ? 450 : 1080, "medium");
  function pose(img: ImageSource) {
    const full = k === 1 || k === 2;
    size(B, compact ? 540 : full ? 1536 : 1086, "high");
    if (full) B.drawImage(img, 0, 0, W, H);
    else {
      // 其余四组沿用原图上下分幅，并避开接缝。
      const split = k === 0 ? 756 : 724,
        y = k % 2 ? split + 2 : 0,
        h = k % 2 ? img.height - y : split - 2;
      const w = Math.min(img.width, h * 1.5),
        a = w / 1.5;
      B.drawImage(img, (img.width - w) / 2, y + (h - a) / 2, w, a, 0, 0, W, H);
    }
    held = undefined;
    cellIndex = -1;
    C = fx;
    fx.clearRect(0, 0, W, H);
  }
  function rect(x: number, y: number, w: number, h: number, c: string | CanvasGradient) {
    C.fillStyle = c;
    C.fillRect(x, y, w, h);
  }
  function line(x: number, y: number, a: number, b: number, c: string, w = 1) {
    C.strokeStyle = c;
    C.lineWidth = w;
    C.beginPath();
    C.moveTo(x, y);
    C.lineTo(a, b);
    C.stroke();
  }
  function shape(pts: number[][], color: string) {
    C.fillStyle = color;
    C.beginPath();
    C.moveTo(pts[0][0], pts[0][1]);
    for (let i = 1; i < pts.length; i++) C.lineTo(pts[i][0], pts[i][1]);
    C.closePath();
    C.fill();
  }
  function glow(x: number, y: number, r: number, color: string, a = 1) {
    if (r < 1 || a <= 0) return;
    C.save();
    C.globalAlpha *= clamp(a);
    C.globalCompositeOperation = "lighter";
    const g = C.createRadialGradient(x, y, 0, x, y, r);
    g.addColorStop(0, color);
    g.addColorStop(0.27, color + "65");
    g.addColorStop(1, color + "00");
    rect(x - r, y - r, r * 2, r * 2, g);
    C.restore();
  }
  function fade(y: number, h: number, a: string, b: string) {
    const g = C.createLinearGradient(0, y, 0, y + h);
    g.addColorStop(0, a);
    g.addColorStop(1, b);
    rect(0, y, W, h, g);
  }
  function dust(now: number) {
    C.save();
    C.globalCompositeOperation = "lighter";
    for (const { i, q, x0, y0 } of motes) {
      const x = x0 + 15 * sin(now * (q + 1) + i),
        y = 620 - ((y0 + now * (22 + q * 65) * (k === 0 ? -5 : 1) + 73000) % 730);
      const a = (0.18 + 0.48 * q) * (0.6 + 0.4 * sin(i + 4 * now));
      C.globalAlpha = a;
      if (!k) line(x, y, x - 1.4, y + 12 * q, tone, q + 0.2);
      else {
        C.fillStyle = i % 4 ? tone : "#ffffff";
        C.beginPath();
        C.ellipse(x, y, q * 3 + 0.6, 0.6 + q, now * q + i, 0, 2 * PI);
        C.fill();
      }
    }
    C.restore();
  }

  function point(a: number[], v: number) {
    const b = 1 - v,
      d = b * b,
      g = v * v;
    return [0, 1].map((i) => b * d * a[i] + 3 * d * v * a[i + 2] + 3 * b * g * a[i + 4] + v * g * a[i + 6]);
  }
  function dash(path: number[], r: number, len: number, color: string, w: number) {
    const start = Math.max(r - len, 0),
      end = Math.min(1, r);
    if (end <= start) return;
    const pts: number[][] = [],
      back: number[][] = [];
    for (let i = 0; i <= 24; i++) {
      const t = lerp(start, end, i / 24),
        [x, y] = point(path, t),
        [xx, yy] = point(path, t + 0.002),
        a = Math.atan2(yy - y, xx - x),
        b = w * Math.sin((PI * i) / 24) ** 0.7;
      const dx = b * sin(a),
        dy = -b * cos(a);
      pts.push([x + dx, y + dy]);
      back.push([x - dx, y - dy]);
    }
    shape(pts.concat(back.reverse()), color);
  }
  function spark(x: number, y: number, r: number, clr = "#fff") {
    if (r < 0.01) return;
    C.save();
    C.translate(x, y);
    shape(
      [
        [0, -r * 1.5],
        [r * 0.14, -r * 0.17],
        [r, 0],
        [r * 0.14, r * 0.14],
        [0, r * 1.5],
        [-r * 0.14, r * 0.14],
        [-r, 0],
        [-r * 0.14, -r * 0.17],
      ],
      clr,
    );
    C.restore();
  }
  function oval(x: number, y: number, a: number, b: number, col: string, w: number, tilt = 0) {
    C.beginPath();
    C.ellipse(x, y, Math.max(0.01, a), Math.max(0.01, b), tilt, 0, PI * 2);
    C.lineWidth = w;
    C.strokeStyle = col;
    C.stroke();
  }

  function lids(t: number) {
    let h = t % (4.43 + k * 0.19),
      f = 0;
    for (let j of [1.19, 3.92]) {
      const v = h - j;
      if (v >= 0 && v < 0.215) f = v < 0.071 ? ease(v / 0.071) : 1 - ease((v - 0.071) / 0.144);
    }
    if (f < 0.04) return;
    for (const [x, y, w, b, r] of eyes[k]) {
      C.save();
      C.translate(x, y);
      C.rotate(r);
      C.scale(w * 0.56, b * 0.7);
      C.beginPath();
      C.moveTo(-1.2, -0.1);
      C.bezierCurveTo(-0.8, -1.43, 0.8, -1.43, 1.2, -0.32);
      const bend = lerp(-1.2, 1.62, f);
      C.bezierCurveTo(0.6, bend, -0.63, bend, -1.2, -0.1);
      C.fillStyle = ["#f6ccc1", "#f4b596", "#f7c2bb", "#edbfa7", "#fed2b4", "#fdcbd2"][k];
      C.fill();
      C.beginPath();
      C.moveTo(-1.14, -0.12);
      C.bezierCurveTo(-0.45, bend, 0.57, bend, 1.22, -0.31);
      C.strokeStyle = "#402033";
      C.lineWidth = 0.35;
      C.stroke();
      C.restore();
    }
  }

  function wisps(t: number) {
    const [x, y, a, b, c, d, h, v, color] = locks[k];
    for (let j = 0; j < 3; j++) {
      const p = 2.6 * t + j * 0.44,
        dy = 8 * sin(p) + 3 * sin(p * 2.22);
      C.save();
      C.globalAlpha = 0.63 - j * 0.13;
      C.lineWidth = 1.3 - j * 0.22;
      C.strokeStyle = color;
      C.beginPath();
      C.moveTo(x, y + j);
      C.bezierCurveTo(
        a,
        b + 4 * sin(p),
        c + j * 7,
        d + dy + j * 6,
        h + 9 * sin(p - 0.63),
        v + 13 * sin(p - 1.3) + j * 6,
      );
      C.stroke();
      C.restore();
    }
  }
  function idleArt(t: number) {
    C.clearRect(0, 0, W, H);
    C.save();
    dust(t);
    wisps(t);
    lids(t);
    const f = sin(2.4 * t) * 0.5 + 0.5;
    if (!k) {
      for (let j = 0; j < 12; j++) {
        const a = (rand(32 + j) + t * (0.45 + 0.36 * rand(j))) % 1;
        C.globalAlpha = (1 - a) ** 2 * 0.79;
        oval(40 + rand(55 + j) * 820, 463 + rand(62 + j) * 136, 8 + 38 * a, 1 + 6 * a, "#c7f6ff", 1.1);
      }
      C.globalAlpha = 0.64;
      glow(429, 168, 51, "#53cdff", f * 0.38);
      spark(459, 39, 7 * f);
    } else if (k === 1) {
      const ids = [
        [52, 130],
        [100, 94],
        [154, 70],
        [220, 45],
        [291, 35],
        [358, 46],
        [422, 68],
        [466, 102],
        [489, 142],
      ];
      for (const [i, [x, y]] of ids.entries()) {
        const w = Math.max(0, cos(t * 2.13 - i * 0.71)) ** 3;
        glow(x, y, 41, "#ff952f", w * 0.42);
        spark(x - 14, y - 25, w * 10, "#fff7d4");
      }
      glow(511, 350, 81, "#ffa433", 0.39 * f);
      spark(624, 68, 10 * f, "#fff8cf");
    } else if (k === 2) {
      glow(178, 124, 139, "#ff8836", 0.17 * f);
      for (const [x, y, z] of [
        [316, 128, 0],
        [392, 148, 2.5],
        [528, 58, 4],
      ])
        spark(x, y, 12 * (0.5 + 0.5 * cos(t * 4 + z)), "#fff6ad");
      const p = (t * 0.32) % 1;
      dash([586, 145, 649, 145, 594, 289, 822, 240], p * 1.44, 0.32, "#ffdcfc", 1);
    } else if (k === 3) {
      for (let j = 0; j < 3; j++) {
        const p = (t * 0.38 + j / 3) % 1;
        C.globalAlpha = 0.72 * (1 - p);
        oval(499, 519, 27 + 142 * p, 8 + 25 * p, "#ffedbf", 1.35);
      }
      C.globalAlpha = 1;
      glow(387, 191, 30, "#fff8bd", f * 0.42);
      spark(386, 186, 6 * f);
      for (let j = 1; j <= 11; j++) {
        const x = ((t * 34 + rand(22 * j) * 1020) % 1020) - 60,
          y = ((rand(j) * 700 + 58 * t) % 680) - 40;
        C.fillStyle = "#fff4e0cc";
        C.beginPath();
        C.ellipse(x + 19 * sin(t + j), y, 6, 2.3, t + j, 0, PI * 2);
        C.fill();
      }
    } else if (k === 4) {
      const p = (t * 0.47) % 1;
      glow(230, 150, 45, "#ff973a", f * 0.62);
      spark(230, 150, 8 * f);
      const [x, y] = point([684, 153, 825, 109, 814, 233, 682, 258], p);
      glow(x, y, 38, "#ffc84d", 0.38 * sin(p * PI));
      C.save();
      C.globalAlpha = 0.56;
      C.translate(603, 151);
      C.rotate(-0.204);
      C.beginPath();
      C.rect(-44, -29, 99, 51);
      C.clip();
      shape(
        [
          [-98 + p * 195, -32],
          [-83 + p * 195, -32],
          [-105 + p * 195, 31],
          [-120 + p * 195, 31],
        ],
        "#fffcec",
      );
      C.restore();
    } else {
      const p = t * 2.8;
      glow(447, 171, 57, "#ef83fc", 0.62 * f);
      spark(447, 171, 13 + f * 13, "#fff7fa");
      for (let j = 0; j < 8; j++)
        spark(
          447 + cos(p + j * 0.79) * 33,
          171 + sin(p + j * 0.79) * 12,
          3 + 1.5 * sin(j + t * 3),
          j % 2 ? "#bdefff" : "#ffa6ff",
        );
      const a = (0.61 * t) % 1;
      C.globalAlpha = (1 - a) * 0.73;
      oval(443, 273, a * 106, a * 24, "#ffa6ff", 1);
    }
    C.restore();
  }

  function nova(x: number, y: number, v: number) {
    if (v <= 0 || v > 1) return;
    const r = 1 - (1 - v) ** 3,
      a = (1 - v) ** 2;
    C.save();
    C.globalAlpha = a;
    C.globalCompositeOperation = "lighter";
    for (let i = 0; i < 85; i++) {
      const z = rand(i + 3) * PI * 2,
        d = r * (85 + 650 * rand(i + 6)),
        u = cos(z),
        b = sin(z);
      line(x + d * u, y + d * b, x + u * d * 1.22, y + b * d * 1.22, i % 5 ? tone : "#ffffff", 1 + rand(i) * 3);
    }
    C.beginPath();
    C.ellipse(x, y, r * 650, r * 300, -0.18, 0, PI * 2);
    C.strokeStyle = tone;
    C.lineWidth = 2 + 8 * a;
    C.stroke();
    C.restore();
    glow(x, y, 300, tone, a);
    glow(x, y, 137, "#ffffff", a);
  }
  function technique(t: number) {
    const a = ease(t / 0.154);
    C.save();
    C.translate(X, 400);
    C.rotate(-0.066);
    C.globalAlpha = a;
    C.beginPath();
    C.rect(-340, 0, 680 * a, 160);
    C.clip();
    shape(
      [
        [-311, 45],
        [299, 15],
        [247, 31],
        [322, 32],
        [257, 111],
        [-263, 132],
        [-239, 117],
        [-338, 117],
      ],
      "#050919bc",
    );
    C.textAlign = "center";
    C.font = "100px ShinjukuBrush,serif";
    C.fillStyle = team.deep;
    C.fillText(team.skill, 4, 112);
    C.fillStyle = "#fff";
    C.fillText(team.skill, 0, 107);
    line(-265, 124, 266, 117, tone, 2);
    C.restore();
  }

  // 同一格通常会停留数次刷新。只在换格时裁切、缩放分镜并绘制上下渐变，
  // 后续直接复制等尺寸底图。所有动态效果仍按原时间在底图上叠加。
  function background(j: number, sheets: ImageSource[]) {
    if (k === 0) {
      // DeepSeek 保留两张 4×4 原始分镜和居中裁幅。
      const i = j % 16,
        img = sheets[j < 16 ? 0 : 1],
        s = img.width / 4,
        h = img.height / 4;
      let tw = Math.min((W / H) * h, s - 4),
        th = (tw * H) / W;
      if (th > h - 4) {
        th = h - 4;
        tw = (th * W) / H;
      }
      C.drawImage(img, (i % 4) * s + (s - tw) * 0.5, (i >> 2) * h + (h - th) * 0.5, tw, th, 0, 0, W, H);
    } else {
      // 特写图分两次使用，上半为开场，下半为合击之后的反应镜头。
      const [close, duet, lead, end] = sheets;
      const insert = j >= 20 && j < 24;
      const a = j < 4 || insert ? close : j < 12 ? duet : j < 16 ? lead : end;
      const cell = j < 4 ? j : j < 12 ? j - 4 : j < 16 ? j : j - 16;
      const columns = a === close || a === duet ? 2 : 4,
        trim = columns === 2 ? 3 : 2;
      const w = a.width / columns,
        h = a.height / 4,
        x = (cell % columns) * w,
        y = Math.floor(cell / columns) * h;
      C.drawImage(a, x + trim * 1.5, y + trim, w - trim * 3, h - trim * 2, 0, 0, W, H);
    }
    fade(0, 98, "#02081187", "#09091400");
    fade(470, 130, "#02061100", "#01030c99");
  }

  function cinema(el: number, sheets: ImageSource[]) {
    const times = exposures[k],
      length = times.length - 1;
    let j = length - 1;
    while (j > 0 && el < times[j]) j--;
    if (C !== B) {
      fx.clearRect(0, 0, W, H);
      size(B, 1086, "medium");
      C = B;
    }
    if (!held) {
      const buffer = typeof document === "undefined"
        ? new OffscreenCanvas(B.canvas.width, B.canvas.height)
        : document.createElement("canvas");
      held = buffer.getContext("2d", { alpha: false, willReadFrequently: true })!;
      size(held, B.canvas.width, "medium");
    }
    if (cellIndex !== j) {
      C = held;
      background(j, sheets);
      C = B;
      cellIndex = j;
    }
    B.save();
    B.resetTransform();
    B.drawImage(held.canvas, 0, 0);
    B.restore();
    const pulse = el - times[length - 2],
      unit = el - times[j];
    C.save();
    C.globalCompositeOperation = "lighter";
    for (const { i, vel, phase, dx, dy } of rays) {
      const r = (((el + 0.8) * (0.6 + vel * 1.3) + phase) % 1) ** 2;
      const x = dx * r * 710,
        y = dy * r * 510,
        stretch = 1 + (j % 16 > 7 ? 0.19 : 0.05) * vel;
      C.globalAlpha = clamp(r * 1.9) * (0.13 + vel * 0.45);
      line(X + x, 279 + y, X + x * stretch, 279 + y * stretch, i % 3 ? tone : "#fff", vel * 1.7 + 0.4);
    }
    C.restore();
    dust(el);
    const beats = j === 0 || j === 8 || j === 16 || j === 24;
    if (beats) glow(X, 236, 500, tone, 0.3 * (1 - ease(unit / 0.1)));
    if (pulse >= 0) {
      nova(X, 243, pulse / 0.59);
      technique(pulse);
    } else if (j % 16 === 7 || (j === 10 && k === 0)) {
      const q = 1 - ease(unit / 0.135);
      glow(X, 244, 147, tone, 0.7 * q);
      rect(
        0,
        245,
        W,
        2,
        tone +
          Math.round(q * 176)
            .toString(16)
            .padStart(2, "0"),
      );
    }
  }

  return { pose, cinema, idle: idleArt, duration: exposures[k].at(-1)! };
}
