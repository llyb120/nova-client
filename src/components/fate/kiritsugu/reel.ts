import { chapterAt, starts, wipes } from "./timing";

const W = 1600,
  H = 900,
  K = "#0c0c0c",
  P = "#ffffff",
  M = "#090f20";
const { min, max, sin, cos, PI, floor } = Math;
const clamp = (v: number, a = 0, b = 1) => max(a, min(b, v)),
  mix = (a: number, b: number, t: number) => a + (b - a) * t;
const r = (t: number, a: number, b: number) => clamp((t - a) / (b - a)),
  smooth = (t: number) => t * t * (3 - 2 * t),
  s = (t: number, a: number, b: number) => smooth(r(t, a, b)),
  out = (t: number, a: number, b: number) => 1 - (1 - r(t, a, b)) ** 3,
  fast = (t: number, a: number, b: number) => 1 - (1 - r(t, a, b)) ** 5;
const rnd = (n: number) => {
  const h = sin(n * 154.218 + 42.17) * 34781.45;
  return h - floor(h);
};
const rect = (x: number, y: number, w: number, h: number) => [x, y, x + w, y, x + w, y + h, x, y + h],
  sl = (l: number, b: number, y: number, u: number, v: number, h: number) => [l, y, u, y, v, h, b, h];

export function createReel(g: CanvasRenderingContext2D, images: HTMLImageElement[]) {
  const canvas = g.canvas;
  let writing = true;
  function block(fn: () => void) {
    g.save();
    fn();
    g.restore();
  }
  function alpha(v: number, fn: () => void) {
    if (v <= 0) return;
    block(() => {
      g.globalAlpha *= min(1, v);
      fn();
    });
  }
  function trace(p: number[]) {
    g.beginPath();
    g.moveTo(p[0], p[1]);
    for (let i = 2; i < p.length; i += 2) g.lineTo(p[i], p[i + 1]);
    g.closePath();
  }
  function fill(c: string, x = 0, y = 0, w = 1600, h = 900) {
    g.fillStyle = c;
    g.fillRect(x, y, w, h);
  }
  function poly(p: number[], c: string) {
    trace(p);
    g.fillStyle = c;
    g.fill();
  }
  function line(p: number[], c: string, w: number) {
    trace(p);
    g.lineWidth = w;
    g.strokeStyle = c;
    g.stroke();
  }
  function mask(p: number[], fn: () => void) {
    block(() => {
      trace(p);
      g.clip();
      fn();
    });
  }
  function panel(p: number[], fn: () => void, bd = 7, bg = P) {
    mask(p, () => {
      if (bg) fill(bg);
      fn();
    });
    if (bd) line(p, K, bd);
  }
  function local(x: number, y: number, rot: number, scale: number, fn: () => void) {
    block(() => {
      g.translate(x, y);
      g.rotate(rot);
      g.scale(scale, scale);
      fn();
    });
  }
  // A 2×2 plate per act. The last two plates hold a wide shot and two reaction shots.
  function shot(id: number, x: number, y: number, w: number, h = 0) {
    const a = id < 24 ? floor(id / 4) : id == 24 ? 6 : 7,
      sx = id < 24 ? (id % 2 ? 775 : 7) : id === 24 ? 0 : 3,
      sy = id < 24 ? (id % 4 >= 2 ? 519 : 7) : id === 24 ? 0 : id == 25 ? 4 : 631,
      sw = id < 24 ? 754 : id == 24 ? 1672 : 1248,
      sh = id < 24 ? 498 : id == 24 ? 941 : 619;
    g.drawImage(images[a], sx, sy, sw, sh, x, y, w, h || (w * sh) / sw);
  }
  function fit(id: number, p: number[], z = 1, fx = 0.5, fy = 0.5, dx = 0.5, dy = 0.5) {
    const xx = [p[0], p[2], p[4], p[6]],
      yy = [p[1], p[3], p[5], p[7]],
      x = min(...xx) - 1,
      y = min(...yy) - 1,
      l = max(...xx) - x + 1,
      b = max(...yy) - y + 1,
      ar = id === 24 ? 1672 / 941 : id > 24 ? 1248 / 619 : 754 / 498;
    const w = max(l, b * ar) * z,
      h = w / ar;
    shot(id, x + clamp(l * dx - w * fx, l - w, 0), y + clamp(b * dy - h * fy, b - h, 0), w, h);
  }
  // These spaced titles have fixed sizes and strings, even during a camera zoom.
  // Measure the glyphs just once, after the embedded fonts have loaded.
  const titles = new Map<string, { glyphs: string[]; widths: number[]; length: number }>();
  function type(
    t: string,
    x: number,
    y: number,
    size = 44,
    f = "book",
    ink = K,
    align: CanvasTextAlign = "left",
    space = 0,
    halo = 0,
  ) {
    if (!writing) return;
    const family = f === "serif" ? f : "Kiri-" + f;
    g.font = (f === "book" ? "700 " : "") + size + "px " + family;
    g.fillStyle = ink;
    g.textAlign = align;
    g.textBaseline = "alphabetic";
    function one(a: string, b: number) {
      if (halo) {
        g.lineJoin = "round";
        g.lineWidth = halo;
        g.strokeStyle = ink == K ? P : K;
        g.strokeText(a, b, y);
      }
      g.fillText(a, b, y);
    }
    if (!space) {
      one(t, x);
      return;
    }
    const key = f + size + "/" + space + "/" + t;
    let title = titles.get(key);
    if (!title) {
      const glyphs = Array.from(t);
      const widths = glyphs.map((a) => g.measureText(a).width);
      const length = widths.reduce((sum, w) => sum + w, 0) + space * (glyphs.length - 1);
      titles.set(key, (title = { glyphs, widths, length }));
    }
    if (align === "center") x -= title.length / 2;
    if (align === "right") x -= title.length;
    g.textAlign = "left";
    for (let i = 0; i < title.glyphs.length; i++) {
      one(title.glyphs[i], x);
      x += title.widths[i] + space;
    }
  }
  function word(
    t: number,
    x: number,
    y: number,
    size: number,
    c: string,
    txt: string,
    rot = -0.06,
    spacing = -4,
    halo = 0,
  ) {
    if (t <= 0 || !writing) return;
    const u = out(t, 0, 0.18);
    local(x + 14 * (1 - u), y, rot, 1 + 0.17 * (1 - u), () =>
      mask(
        rect(-size * 0.3, -size * 1.38, (Array.from(txt).length + 0.6) * size * out(t, 0, 0.33), size * 1.91),
        () => type(txt, 0, 0, size, "ink", c, "left", spacing, halo),
      ),
    );
  }
  function strip(t: number, x: number, y: number, txt: string, size = 42, dark = false) {
    if (t <= 0 || !writing) return;
    const w = size * (txt.length + 1.13),
      h = size * 1.82,
      ink = dark ? P : K;
    mask(rect(x - 4, y - 4, (w + 8) * out(t, 0, 0.24), h + 8), () => {
      poly(rect(x, y, w, h), dark ? K : P);
      line(rect(x, y, w, h), K, 3.6);
      type(txt, x + size * 0.55, y + 1.23 * size, size, "book", ink);
    });
  }
  function vert(t: number, x: number, y: number, txt: string, size = 43, dark = false) {
    if (t <= 0 || !writing) return;
    const h = size * (1.12 * txt.length + 1),
      w = size * 1.75;
    mask(rect(x - 5, y - 5, w + 10, (h + 10) * out(t, 0, 0.39)), () => {
      poly(rect(x, y, w, h), dark ? K : P);
      line(rect(x, y, w, h), K, 3.5);
      Array.from(txt).forEach((a, i) =>
        type(a, x + w / 2, y + (i * 1.12 + 1.45) * size, size, "book", dark ? P : K, "center"),
      );
    });
  }
  function say(
    t: number,
    x: number,
    y: number,
    rx: number,
    ry: number,
    tx: number,
    ty: number,
    ls: string[],
    n = 44,
  ) {
    if (t <= 0 || !writing) return;
    const start = out(t, 0, 0.17),
      P1 = (a: number): [number, number] => [rx * cos(a), ry * sin(a)],
      theta = Math.atan2((ty - y) / ry, (tx - x) / rx),
      q = 0.118;
    alpha(start, () =>
      local(x, y, 0, 0.83 + 0.17 * start, () => {
        g.beginPath();
        g.ellipse(0, 0, rx, ry, 0, theta + q, theta + 2 * PI - q);
        g.quadraticCurveTo(...P1(theta - 0.033), tx - x, ty - y);
        g.lineTo(...P1(theta + q));
        g.closePath();
        g.fillStyle = P;
        g.fill();
        g.lineWidth = 4.2;
        g.strokeStyle = K;
        g.lineJoin = "round";
        g.stroke();
        ls.forEach((a, i) => type(a, 0, (i - (ls.length - 1) * 0.5) * n * 1.4 + n * 0.34, n, "book", K, "center"));
      }),
    );
  }
  function streak(t: number, n: number, dir = 1, amp = 1) {
    if (amp <= 0) return;
    alpha(amp, () => {
      for (let i = 0; i < n; i++) {
        let x = ((rnd(i * 3) * 2200 + ((dir * t * (2150 + 700 * rnd(i + 70))) % 2200) + 2200) % 2200) - 300;
        let y = rnd(i + 12.4) * 840,
          i1 = y > 416 ? 1 : -1;
        y = i1 < 0 ? y * 0.55 : 900 - y * 0.5;
        let L = 100 + 450 * rnd(i + 130);
        poly([x, y, x + L, y - L * 0.064, x + L * 0.33, y - L * 0.021 + 1.5 + rnd(i) * 3], i % 3 === 0 ? P : K);
      }
    });
  }
  function flakes(time: number, x: number, y: number, dx: number, dy: number, n: number, c = K, wide = 1) {
    for (let j = 0; j < n; j++) {
      let f = rnd(j + 14),
        u = (time * (0.18 + 0.17 * f) + rnd(j + 330)) % 1;
      let a = x + dx * u + wide * ((rnd(j + 19) - 0.5) * 225 + sin(time * 2.7 + j) * 16),
        b = y + dy * u + (rnd(j + 90) - 0.5) * wide * 300 + 18 * sin(u * 8 + j);
      const w = (4 + f * 16) * Math.pow(sin(u * PI), 0.48);
      if (w < 1) continue;
      local(a, b, -0.5 + 0.84 * sin(time * 2 + j * 15.8), w, () => poly([-1, 0, 0.64, -0.3, 1.17, 0, 0.27, 0.25], c));
    }
  }
  function scatter(t: number, x: number, y: number, n: number, dist: number, c: string) {
    if (t < 0) return;
    for (let j = 1; j <= n; j++) {
      const rnd1 = rnd(j),
        v = r(t, rnd1 * 0.15, 1.12 + rnd(j + 3) * 0.56);
      if (v === 1 || !v) continue;
      const d = dist * (0.36 + 0.65 * rnd(j + 26)) * (1 - (1 - v) ** 1.8),
        a = j * 2.4002;
      local(x + cos(a) * d, y + sin(a) * d + v * v * 191, v * 6 + j, (10 + 26 * rnd1) * (1 - v), () =>
        poly([-1, 0.12, 0.83, -0.42, 0.29, 0.36], c),
      );
    }
  }
  function speedBrush(x: number, y: number, w: number, c: string) {
    poly([x, y, x + w * 0.22, y - 6, x + w * 0.81, y - 8, x + w, y - 4, x + w * 0.74, y - 2, x + w * 0.21, y + 6], c);
    poly([x + w * 0.12, y + 11, x + w * 0.46, y + 4, x + w * 0.71, y + 4], c);
  }
  function smoke(t: number, x: number, y: number, h: number) {
    block(() => {
      g.translate(x, y);
      g.scale(h, h);
      g.beginPath();
      g.moveTo(0, 0);
      g.bezierCurveTo(-14, -38 + sin(t) * 17, -59, -2, -69 - 9 * cos(t * 1.94), -59);
      g.bezierCurveTo(
        -78 - 18 * sin(t * 2.4),
        -101,
        4 + 5 * cos(t * 2),
        -119,
        -28 + 18 * sin(t * 1.63),
        -188 - 16 * sin(t),
      );
      g.strokeStyle = "#191919";
      g.lineWidth = 1.3;
      g.stroke();
    });
  }
  function title(t: number, x: number, y: number, wording = "卫宫切嗣") {
    if (t < 0 || !writing) return;
    local(x, y, 0, 1, () => {
      alpha(out(t, 0, 0.32), () => {
        type("MASTER", 0, 0, 32, "serif", K, "left", 7);
        fill(K, 160, -13, 69, 2.7);
        type("魔术师杀手", 250, 0, 28, "book", K, "left", 3);
      });
      word(t - 0.06, -12, 205, 143, K, wording, -0.067, -7);
      alpha(out(t, 0.29, 0.56), () => type("EMIYA KIRITSUGU", 2, 260, 27, "serif", K, "left", 9));
    });
  }
  // All coordinates, cuts and easing below are in the approved 1600 × 900 storyboard.
  function mageKiller(t: number) {
    fill(P);
    if (t < 4.17) {
      const f = s(t, 0, 3.28),
        w = 1440 + 101 * f,
        x = 268 - f * 68,
        y = -31 - 49 * f;
      shot(0, x, y, w);
      alpha(0.36, () => smoke(t, x + w * 0.247, y + w * 0.425, w / 1070));
      vert(t - 0.14, 248, 184, "我啊，", 48);
      vert(t - 0.66, 114, 306, "曾经想成为", 48, true);
      if (t >= 2.12) {
        const u = out(t, 2.12, 2.46),
          a = -927 + u * 926,
          pp = sl(a - 90, a - 90, -30, a + 971, a + 675, 930);
        panel(
          pp,
          () => {
            shot(1, a - 341 + 20 * s(t, 2.15, 3), -70, 1524);
            word(t - 2.32, a + 125, 629, 122, K, "咔哒", -0.22, -4, 9);
          },
          11,
        );
      }
      if (t >= 2.96) {
        let f = out(t, 2.96, 3.19),
          w = 1652 + 115 * r(t, 3, 4.16),
          y = (1 - f) * 300;
        const p = [-20, 39 + y, 1620, 253 + y, 1620, 853 - y, -20, 639 - y];
        alpha(0.33 * f, () => fill(K));
        panel(p, () => shot(2, (1600 - w) * 0.51, 446 - w * 0.311, w), 11);
      }
    } else {
      const u = fast(t, 4.17, 4.67),
        f = s(t, 4.18, 7.82);
      const w = 1437 + 82 * f + (1 - u) * 117;
      shot(3, 478 - 37 * f + 70 * (1 - u), -28 - 12 * f, w);
      title(t - 4.28, 86, 282);
      alpha(s(t, 5, 5.4), () => {
        type("「正义的伙伴。」", 75, 699, 52, "book");
        speedBrush(97, 739, 293, K);
      });
    }
  }
  function timeAlter(t: number) {
    fill(P);
    if (t < 4.54) {
      const u = out(t, 1.18, 1.56),
        z = s(t, 0, 1.82),
        w = 1620 + 128 * z;
      shot(4, -16 - 49 * u, -6 - z * 15, w);
      strip(t - 0.1, 80, 748, "爱因兹贝伦城", 42);
      if (t >= 1.18) {
        let p = sl(1601 - u * 875, 1900 - u * 1402, -20, 2000, 2040, 920),
          w = 1620 - (1 - out(t, 1.16, 1.76)) * 200 + 202 * s(t, 1.36, 3);
        panel(
          p,
          () => {
            shot(5, 1610 - w * 0.84 + (1 - u) * 591, -20 - (w - 1360) * 0.38, w);
            scatter(t - 1.39, 1460, 334, 28, 335, K);
          },
          10,
        );
        alpha(1 - s(t, 1.32, 1.69), () => poly([p[0] - 23, 0, p[0] + 58, 0, p[6] + 21, 901, p[6] - 67, 901], P));
      }
      if (t > 2.54) {
        let f = out(t, 2.54, 2.85),
          y = (1 - f) * 367,
          pp = rect(-20, 81 + y, 1640, (367 - y) * 2);
        alpha(0.58 * f, () => fill(K));
        panel(
          pp,
          () => {
            fit(6, pp, 1.0 + 0.062 * r(t, 2.54, 4.55), 0.503, 0.502);
            say(t - 2.76, 305, 431, 191, 215, 650, 536, ["固有时", "制御——"], 59);
          },
          10,
        );
      }
    } else {
      const j = t - 4.54,
        u = fast(j, 0, 0.39),
        z = 1 - out(j, 0, 0.78),
        plane = 1480 - 126 * u + 32 * s(j, 0.44, 2.68);
      shot(7, 277 + 442 * (1 - u) - 75 * s(j, 0.42, 2.62), -43 - 15 * z, plane);
      streak(j, 64, 1, 0.19 + 0.81 * z);
      if (j > 0.13) {
        let x = -600 + 600 * out(j, 0.13, 0.44);
        poly([x - 160, -4, x + 575, -4, x + 302, 900, x - 160, 900], P);
        poly([x + 562, -4, x + 580, 0, x + 302, 900], K);
        local(x + 46, 497, -0.115, 1, () => {
          type("TIME ALTER", 20, -148, 34, "serif", K, "left", 6);
          word(j - 0.18, -3, 0, 114, K, "二倍速！", 0, -9);
          speedBrush(9, 57, 315, K);
        });
      }
    }
  }
  function geas(t: number) {
    fill(P);
    if (t < 6.5) {
      const z = s(t, 0, 2.02),
        u = out(t, 2.13, 2.61),
        p = sl(-30, -30, -20, 1624 - u * 844, 1624 - u * 1068, 920);
      panel(
        p,
        () => {
          const w = 1620 + 317 * (1 - z) - 224 * u;
          shot(8, 815 - w * 0.518 - 344 * u, -(1 - z) * 88, w);
          alpha(1 - s(t, 2.05, 2.36), () => {
            strip(t - 0.09, 682, 90, "以索拉的性命，", 40);
            strip(t - 0.76, 682, 182, "换一纸契约。", 40);
          });
        },
        0,
      );
      if (t > 2.13) {
        const q = sl(p[2] + 4, p[4] + 4, -20, 2000, 2000, 920);
        panel(
          q,
          () => {
            const w = 1370 + 63 * s(t, 2.48, 4.66);
            shot(9, 1245 - w * 0.583 + (1 - u) * 530, -5, w);
          },
          10,
        );
        say(t - 2.45, 878, 605, 160, 221, 1123, 598, ["以令咒", "命之。", "Lancer，", "自尽吧。"], 48);
      }
      if (t > 4.63) {
        let u = out(t, 4.63, 4.91),
          z = out(t, 4.63, 5.58),
          pp = [-42, 1412 - 986 * u, 1642, 1243 - 925 * u, 1642, 920, -42, 920];
        alpha(0.42 * u, () => fill(K));
        panel(
          pp,
          () => {
            let w = 1980 - 340 * z;
            shot(10, 612 - 0.38 * w, 599 - w * 0.166 + (1 - u) * 728, w);
            say(t - 4.98, 1267, 608, 171, 144, 918, 660, ["主君……？"], 49);
          },
          10,
        );
      }
    } else {
      const f = s(t, 6.49, 9.56),
        w = 1359 + 63 * (1 - f),
        x = (1600 - w) / 2;
      shot(11, x, 900 - (w * 498) / 754, w);
      flakes(t - 6, 501, 414, 750, -566, 64, K, 0.65);
    }
  }
  function grail(t: number) {
    fill(P);
    if (t < 5.1) {
      let f = s(t, 0.06, 3.8),
        u = s(t, 2.18, 2.91),
        w = 1332 + 104 * f,
        x = 800 - w / 2 - 334 * u;
      shot(12, x, -22 - 38 * f, w);
      if (t < 2.73)
        alpha(1 - s(t, 2.22, 2.68), () => {
          vert(t - 0.24, 1388, 118, "圣杯借用了", 41);
          vert(t - 0.85, 1295, 282, "她的模样。", 41);
        });
      if (t >= 2.18) {
        const q = sl(1622 - 729 * u, 1660 - 894 * u, -10, 1920, 1920, 910);
        panel(
          q,
          () => {
            const w = 1430 + 73 * s(t, 2.82, 5.2);
            shot(13, 1244 - 0.527 * w + (1 - u) * 400, -39, w);
          },
          7,
        );
        say(t - 2.75, 905, 615, 155, 206, 1115, 586, ["切嗣，", "我们", "回家吧。"], 48);
      }
    } else {
      let f = out(t, 5.08, 5.76),
        v = s(t, 5.54, 8.1),
        w = 1641 + 212 * (1 - f) + 99 * v;
      shot(14, (1600 - w) * 0.56, -55 - 0.158 * (w - 1641), w);
      flakes(t - 4.91, 294, 508, -384, -418, 25, K, 1.27);
      if (t > 6.87) {
        let u = out(t, 6.87, 7.29),
          q = [-20, 925 - 450 * u, 1620, 925 - 551 * u, 1620, 920, -20, 920];
        const w = 1600 + 115 * s(t, 7.1, 9.61),
          x = -0.49 * (w - 1600),
          y = 902 - (w * 498) / 754 + (1 - u) * 508;
        panel(
          q,
          () => {
            shot(15, x, y, w);
            const tx = x + w * 0.459,
              ty = y + w * 0.61,
              b = clamp((t - 8.32) * 2);
            if (t > 8.31) {
              g.fillStyle = "#111";
              g.beginPath();
              g.ellipse(tx, ty - 3, 16, 41, 0, 0, 2 * PI);
              g.fill();
              if (b < 1)
                local(tx, ty - 8 + 250 * b * b, 0, 0.8, () => {
                  g.fillStyle = P;
                  g.beginPath();
                  g.moveTo(0, -48);
                  g.bezierCurveTo(2, -17, 13, -8, 12, 2);
                  g.bezierCurveTo(11, 18, -10, 18, -11, 4);
                  g.bezierCurveTo(-11, -6, 0, -21, 0, -48);
                  g.fill();
                });
            }
            alpha(s(t, 7.35, 7.95), () => {
              type("……对不起，爱丽。", 72, 793, 48, "book", P, "left", 2, 7);
            });
          },
          9,
        );
      }
    }
  }
  function commandSeal(t: number) {
    fill(K);
    const f = out(t, 0, 1.17),
      u = out(t, 1.71, 2.05),
      v = out(t, 3.21, 3.52);
    if (t < 4.91) {
      const w = 1624 + 785 * (1 - f) - 217 * u;
      shot(16, 761 - w * 0.438 - 270 * (1 - f) - 290 * u, -48 - 319 * (1 - f), w);
      if (t < 2.02)
        alpha(1 - s(t, 1.78, 2.02), () => say(t - 0.34, 1374, 454, 173, 195, 1070, 469, ["以令咒", "命之。"], 56));
      if (t >= 1.71) {
        const q = sl(1656 - 754 * u - 128 * v, 1946 - 1284 * u - 121 * v, -10, 2135, 2135, 910);
        panel(
          q,
          () => {
            let w = 1459 + 73 * s(t, 1.77, 3.28);
            shot(17, 1217 - w * 0.506 + (1 - u) * 440 - 334 * v, -9, w);
            if (t < 3.21) say(t - 1.92, 922, 655, 139, 168, 1130, 545, ["住手，", "切嗣！"], 47);
          },
          10,
        );
      }
      if (t >= 3.21) {
        const q = sl(1700 - 492 * v, 1888 - 908 * v, -10, 2222, 2222, 915);
        panel(
          q,
          () => {
            let w = 1420 + 48 * s(t, 3.27, 4.9);
            shot(18, 1305 - 0.554 * w + (1 - v) * 308, -24, w);
          },
          11,
        );
        strip(t - 3.43, 117, 710, "再以令咒命之——", 48, true);
      }
    } else {
      const j = t - 4.91,
        u = out(j, 0.1, 0.38),
        kick = 1 - out(j, 0.23, 0.72);
      const w = 1140 + 68 * (1 - s(j, 0.44, 2.94)),
        x = 1608 - w,
        y = 902 - (w * 498) / 754;
      const ax = x + w * 0.25,
        ay = y + w * 0.515,
        bx = x + w * 0.764,
        by = y + w * 0.177;
      const cut = sl(1002 - 64 * u, 419 - 47 * u, -20, 1910, 1910, 920);
      mask(cut, () => {
        shot(19, x, y, w);
        if (u < 1) {
          let xa = mix(ax, bx, u),
            ya = mix(ay, by, u);
          poly([xa - 41, ya - 41, bx + 68, by - 80, bx + 124, by + 16, xa + 31, ya + 48], K);
          poly([xa - 70, ya + 32, xa + 78, ya - 51, xa + 10, ya + 19], P);
        }
        if (j > 0.245) {
          const v = 1 - out(j, 0.245, 0.55);
          poly([ax, ay, bx - 50 * v, by - 100 * v, bx + 76 * v, by + 81 * v], P);
          scatter(j - 0.265, bx + 100, by - 13, 43, 411, P);
        }
      });
      poly([cut[0] - 15, 0, cut[0] - 5, 0, cut[6] - 2, 900], P);
      if (j > 0.19) {
        local(49 + kick * 11, 378 + kick * 10, -0.105, 1, () => {
          alpha(out(j, 0.19, 0.38), () => {
            type("Saber", 8, -95, 77, "print", P);
            fill(P, 221, -117, 196, 3);
          });
          word(j - 0.23, -16, 121, 139, P, "毁掉圣杯！", 0, -14);
        });
      }
    }
  }
  function cinder(t: number) {
    for (let i = 0; i < 67; i++) {
      const v = rnd(45 + i),
        u = (t * (0.085 + 0.15 * v) + rnd(i + 333)) % 1,
        x = rnd(i + 999) * 1750 - 158 + u * 108 + 29 * sin(i * 5 + u * 9);
      const y = (1 - u) * 978 - 40;
      alpha(0.27 + 0.5 * v, () =>
        local(x, y, -1 - 0.34 * sin(i + t * 3), 2 + v * 6, () =>
          poly([-1, 0.23, 0.6, -0.51, 1.66, 0.1, 0, 0.62], y < 288 ? P : K),
        ),
      );
    }
  }
  function rescue(t: number) {
    fill(P);
    if (t < 3.14) {
      const z = 1 - s(t, 0.04, 3.6),
        w = 1624 + 138 * z;
      shot(20, (1600 - w) * 0.5, 908 - (w * 498) / 754, w);
      cinder(t);
      strip(t - 0.36, 91, 136, "有人吗……", 47);
      strip(t - 1.19, 1043, 494, "还有谁活着吗？", 45);
    } else if (t < 7.86) {
      const z = out(t, 3.14, 4.48),
        u = s(t, 5.22, 5.91);
      const w = 1590 + 1390 * (1 - z) - 211 * u;
      shot(21, 798 - w * 0.587 + 415 * u, 908 - (w * 498) / 754, w);
      if (t < 5.29) alpha(1 - s(t, 5.02, 5.29), () => strip(t - 3.85, 110, 162, "……有呼吸。", 42));
      if (t > 5.22) {
        const p = sl(-40, -40, -5, -54 + 933 * u, -154 + 839 * u, 912);
        panel(
          p,
          () => {
            const w = 1434 + 79 * s(t, 5.81, 7.9);
            shot(22, 392 - 0.31 * w - (1 - u) * 491, -28, w);
          },
          9,
        );
      }
    } else {
      const j = t - 7.86,
        f = s(j, 0, 3.75),
        w = 1718 - 290 * f,
        x = 730 - 0.51 * w + 371 * f,
        y = -49 + 32 * f;
      shot(23, x, y, w);
      if (j > 0.3) alpha(1 - s(j, 1.63, 2.48), () => strip(j - 0.27, 90, 731, "……太好了。", 48));
      if (j > 1.8) {
        const z = s(j, 1.8, 2.7);
        mask(sl(-30, -30, 0, 702 * z - 22, 412 * z - 22, 900), () => {
          fill(P);
          type("「明明是我被救了。」", 56, 241, 41, "book", K);
          alpha(s(j, 2.55, 3.03), () => {
            type("可他看起来，", 74, 341, 43);
            type("比我还要高兴。", 74, 414, 43);
          });
          if (j > 3.14) {
            word(j - 3.13, 55, 647, 88, K, "正义的伙伴", -0.086, -6);
            alpha(s(j, 3.45, 3.89), () => type("Fate / Zero", 78, 727, 40, "print"));
          }
        });
        if (j > 2.62) alpha(s(j, 2.62, 3.4), () => poly([680, 0, 693, 0, 393, 900], K));
      }
    }
  }
  function moon(t: number) {
    fill(M);
    if (t < 5.86) {
      const z = s(t, 0, 6),
        w = 1631 + 198 * z;
      shot(24, (1600 - w) * 0.5, 450 - w * 0.278, w);
      alpha(s(t, 0.15, 0.75) * (1 - s(t, 3, 3.6)), () => {
        type("五年后  ·  卫宫邸", 84, 106, 32, "book", "#c5d8fe", "left", 4);
        word(t - 0.36, 65, 221, 92, "#e3efff", "月下的约定");
      });
      alpha(s(t, 2.18, 2.81), () =>
        type("「我啊，曾经想成为正义的伙伴。」", 800, 832, 47, "book", P, "center", 2, 5),
      );
      if (t > 5.28) alpha(0.72 * s(t, 5.28, 5.86), () => fill(M));
    } else {
      const u = s(t, 8.13, 9.04),
        v = s(t, 5.8, 9);
      if (t < 6.35) alpha(0.28 * (1 - s(t, 5.86, 6.35)), () => shot(24, -114, -58, 1828));
      const p = rect(0, 78 - 103 * u, 1600, 726 - 294 * u);
      alpha(s(t, 5.86, 6.23), () => panel(p, () => fit(25, p, 1.01 + 0.09 * v, 0.51, 0.44), 0, M));
      alpha(s(t, 6.25, 6.92), () => type("「那就由我替你实现吧！」", 80, 707 - 393 * u, 46, "book", P, "left", 0, 6));
      if (u > 0) {
        const q = rect(0, 920 - u * 483, 1600, 486);
        panel(
          q,
          () => {
            fit(26, q, 1.01 + 0.055 * s(t, 9, 12.4), 0.44, 0.52);
          },
          0,
          M,
        );
        alpha(s(t, 9.22, 9.93), () => type("「啊……那我就放心了。」", 1513, 787, 42, "book", P, "right", 0, 5));
      }
    }
  }
  const seq = [mageKiller, timeAlter, geas, grail, commandSeal, rescue, moon];
  return function paint(t: number, letters = true) {
    writing = letters;
    t = clamp(t, 0, starts[7] - 0.001);
    g.setTransform(canvas.width / W, 0, 0, canvas.height / H, 0, 0);
    const i = chapterAt(t),
      dt = t - starts[i],
      wipe = wipes[i];
    if (dt < wipe) {
      const z = s(dt, 0, wipe);
      seq[i - 1](starts[i] - starts[i - 1] + dt * 0.16);
      if (i === 3) {
        mask([-4, -4, 1604, -4, 1604, 1350 * z - 446, 0, 1350 * z], () => seq[i](dt));
        poly([0, 1350 * z - 4, 1600, 1350 * z - 457, 1600, 1350 * z - 440], K);
      } else if (i === 4) {
        const h = z * 455;
        mask(rect(-5, 450 - h, 1610, h * 2), () => seq[i](dt));
      } else {
        const x = 1960 * z,
          p =
            i === 2
              ? [0, 0, 1600, 0, 1600, 1140 * z - 230, 0, 1140 * z]
              : i === 5
                ? [1600, 0, 1600, 900, 1880 - x, 900, 1600 - x, 0]
                : sl(-10, -10, -10, x, x - 309, 911);
        mask(p, () => seq[i](dt));
        if (i === 1) poly([x - 13, 0, x + 4, 0, x - 307, 900, x - 368, 900], K);
      }
    } else seq[i](dt);
  };
}
