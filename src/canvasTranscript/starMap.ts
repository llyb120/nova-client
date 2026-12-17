import type { BackdropTheme } from "./base";
import catalog from "./skyCatalog.json";

/**
 * 首页和会话共用原版的恒星时和球面立体投影。亮星、暗星、连线、赤道网格和鼠标
 * 命中位置均由同一时刻的天球坐标得到。只有银河云气使用程序纹理。
 */
const D2R = Math.PI / 180;
const ATLAS_RAIL = 52;
const ATLAS_TITLE = 44;
const CENTER_DEC = 18;

interface SkyFigure { name: string; path: string }

export interface SkyStar {
  x: number;
  y: number;
  name: string;
  mag: number;
  figure?: SkyFigure;
}

export interface SkyFrame {
  time: number;
  centerHours: number;
  centerDec: number;
  stars: SkyStar[];
}

// 离线 J2000 星表，数据源及再生成步骤见 scripts/build-star-catalog.mjs。
// 赤经以经度保存，色指数以 0.1 为单位。没有测光数据的折点只连线，不画星。
type Entry = [number, number, number | null, number, string?];
const STARS = (catalog.stars as Entry[]).map(([lon, dec, mag, bv, name]) => ({
  ra: ((lon + 360) % 360) / 15, dec, mag, bv, name,
}));
const FIGURES = catalog.figures.map(figure => ({
  ...figure,
  ids: [...new Set(figure.paths.flat())],
})).sort((a, b) => a.rank - b.rank);

/* ===== 伪随机（固定种子，星野可复现） ===== */

function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a |= 0;
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/* ===== 银河数据 ===== */

/**
 * 银道坐标（l, b 均为度）→ 赤道坐标（J2000）。
 * 用正交基向量实现（e1=银心方向、e3=北银极），已对着银心/天鹅座/船底座等已知点校验。
 */
function galacticToEquatorial(lDeg: number, bDeg: number): { ra: number; dec: number } {
  const alphaP = 192.859508 * D2R; // 北银极赤经
  const deltaP = 27.128336 * D2R; // 北银极赤纬
  // 银心方向的赤道矢量（RA 17h45.6m, Dec -28°56′）
  const raC = 17.76 * 15 * D2R;
  const decC = -28.94 * D2R;
  const e1: [number, number, number] = [
    Math.cos(decC) * Math.cos(raC),
    Math.cos(decC) * Math.sin(raC),
    Math.sin(decC),
  ];
  const e3: [number, number, number] = [
    Math.cos(deltaP) * Math.cos(alphaP),
    Math.cos(deltaP) * Math.sin(alphaP),
    Math.sin(deltaP),
  ];
  // e2 = e3 × e1（归一化）
  const cx = e3[1] * e1[2] - e3[2] * e1[1];
  const cy = e3[2] * e1[0] - e3[0] * e1[2];
  const cz = e3[0] * e1[1] - e3[1] * e1[0];
  const n = Math.hypot(cx, cy, cz);
  const e2: [number, number, number] = [cx / n, cy / n, cz / n];
  const l = lDeg * D2R;
  const b = bDeg * D2R;
  const v = [0, 1, 2].map(
    (i) => Math.cos(b) * Math.cos(l) * e1[i] + Math.cos(b) * Math.sin(l) * e2[i] + Math.sin(b) * e3[i],
  );
  const dec = Math.asin(Math.max(-1, Math.min(1, v[2]))) / D2R;
  let ra = Math.atan2(v[1], v[0]) / D2R / 15;
  ra = ((ra % 24) + 24) % 24;
  return { ra, dec };
}

/** 距银心的银经差（0-180 度） */
function dlFromCore(l: number): number {
  return Math.min(l, 360 - l);
}

interface MilkyClump {
  ra: number;
  dec: number;
  size: number; // 角半径，度
  b: number; // 亮度权重 0-1
  cool: number; // 0=中性偏暖 1=冷蓝
}

/**
 * 银河：沿银道面撒数百个星团。银纬用高斯分布（带宽随银经变化），
 * 银心高亮、天鹅座次峰，色温与亮度带抖动，叠出云气感。只生成一次。
 */
const MILKY_CLUMPS: MilkyClump[] = (() => {
  const rand = mulberry32(20250615);
  const clumps: MilkyClump[] = [];
  // 高斯采样（Box-Muller）
  const gauss = () => {
    const u = Math.max(rand(), 1e-9);
    return Math.sqrt(-2 * Math.log(u)) * Math.cos(2 * Math.PI * rand());
  };
  for (let i = 0; i < 520; i++) {
    const l = rand() * 360;
    const dl = dlFromCore(l);
    const dlCyg = Math.min(Math.abs(l - 80), 360 - Math.abs(l - 80));
    const bright =
      0.15 + 0.85 * Math.exp(-((dl / 62) ** 2)) + 0.28 * Math.exp(-((dlCyg / 32) ** 2));
    const width = 6.5 + 6.5 * Math.exp(-((dl / 50) ** 2)); // 银心鼓胀
    const b = gauss() * width;
    if (Math.abs(b) > width * 2.2) continue; // 远尾巴裁掉，省得画飞点
    const eq = galacticToEquatorial(l, b);
    clumps.push({
      ra: eq.ra,
      dec: eq.dec,
      size: 3 + rand() * rand() * 11, // 3°-14°，偏小概率大
      b: Math.min(1, bright * (0.55 + rand() * 0.75)),
      cool: Math.min(1, Math.max(0, 0.3 + gauss() * 0.35)),
    });
  }
  return clumps;
})();

function dustCenter(l: number): number {
  return 1.6 * Math.sin(l * D2R * 3) + 0.7 * Math.sin(l * D2R * 11);
}

/** 银心方向（人马座），银河最亮点的辉光锚点 */
const GALACTIC_CORE = galacticToEquatorial(0, 0);

/**
 * 大裂谷尘埃带：银心到天鹅座之间沿银道面的暗带，只存赤道坐标，
 * 绘制时在云气层上 destination-out 擦出裂缝，银河才有“分叉”感。
 */
const RIFT_CLUMPS: Array<{ ra: number; dec: number; size: number }> = (() => {
  const rand = mulberry32(112358);
  const gauss = () => {
    const u = Math.max(rand(), 1e-9);
    return Math.sqrt(-2 * Math.log(u)) * Math.cos(2 * Math.PI * rand());
  };
  const rift: Array<{ ra: number; dec: number; size: number }> = [];
  for (let i = 0; i < 140; i++) {
    const l = -18 + i * 0.8;
    const branch = i % 3 === 0;
    const eq = galacticToEquatorial(l, dustCenter(l) + (branch ? 4.5 : 0) + gauss() * 0.65);
    const taper = Math.min(1, (l + 20) / 15, (95 - l) / 15);
    rift.push({ ra: eq.ra, dec: eq.dec, size: (branch ? 2 : 3.2) * taper + rand() * 1.4 });
  }
  return rift;
})();

/** 银河云气低分层复用，避免每 30s 重建分配 */
let milkyLayer: HTMLCanvasElement | null = null;

/* ===== 恒星时与投影 ===== */

function siderealDeg(now: number): number {
  const jd = now / 86400000 + 2440587.5;
  const d = jd - 2451545.0;
  const gmst = 280.46061837 + 360.98564736629 * d;
  return ((gmst % 360) + 360) % 360;
}

interface Projection {
  cx: number;
  cy: number;
  s: number;
  raC: number;
  sinC: number;
  cosC: number;
}

function makeProjection(width: number, height: number, now: number): Projection {
  const decC = CENTER_DEC * D2R; // 中心赤纬固定在中北纬天空
  return {
    cx: width * 0.5,
    cy: height * 0.5,
    s: Math.min(width, height) * 0.3,
    raC: siderealDeg(now) * D2R,
    sinC: Math.sin(decC),
    cosC: Math.cos(decC),
  };
}

/**
 * 球面立体投影（约 160° 广角）。
 * 返回值里的 s 是该点处的局部放大率（视场中心 = 1，边缘最大约 3）。广角投影会把边缘面元
 * 拉大，云气团块必须按 s 一起放大，否则银河带靠近视场边缘时会相对收缩，看着被“掐”细。
 */
function project(p: Projection, star: { ra: number; dec: number }): { x: number; y: number; s: number } {
  const dec = star.dec * D2R;
  const dRa = star.ra * 15 * D2R - p.raC;
  const sinD = Math.sin(dec);
  const cosD = Math.cos(dec);
  const denom = 1 + p.sinC * sinD + p.cosC * cosD * Math.cos(dRa);
  // 对跖点在投影的无穷远处，不能把它截成画面中心的假星。
  if (denom < 1e-8) return { x: -1e7, y: -1e7, s: 3 };
  const k = (2 * p.s) / denom;
  return {
    x: p.cx + k * cosD * Math.sin(dRa),
    y: p.cy - k * (p.cosC * sinD - p.sinC * cosD * Math.cos(dRa)),
    // 切向放大率 2/(1+cosθ)； θ 接近 180°（观测者背后）时不让它爆炸。
    s: Math.min(3, Math.max(0.75, 2 / Math.max(denom, 0.667))),
  };
}

/* ===== 星光精灵 ===== */

type Rgb = [number, number, number];

/**
 * 生成一颗星的离屏精灵：多层径向渐变（光晕→中晕→亮核）+ 微弱十字衍射芒。
 * 比单圆点柔和得多，多尺度叠加后接近真实相机里的星点。
 */
function makeStarSprite(color: Rgb, spiky: boolean): HTMLCanvasElement {
  const size = 64;
  const half = size / 2;
  const c = document.createElement("canvas");
  c.width = size;
  c.height = size;
  const g = c.getContext("2d")!;
  const [r, gr, b] = color;
  const rgba = (a: number) => `rgba(${r},${gr},${b},${a.toFixed(3)})`;

  const blob = (radius: number, alpha: number, stops: Array<[number, number]>) => {
    const grad = g.createRadialGradient(half, half, 0, half, half, radius);
    for (const [pos, a] of stops) grad.addColorStop(pos, rgba(a * alpha));
    g.fillStyle = grad;
    g.beginPath();
    g.arc(half, half, radius, 0, Math.PI * 2);
    g.fill();
  };

  blob(half, 0.28, [[0, 1], [0.3, 0.45], [1, 0]]); // 外晕
  blob(half * 0.36, 0.85, [[0, 1], [0.5, 0.5], [1, 0]]); // 中晕
  blob(half * 0.11, 1, [[0, 1], [0.6, 0.85], [1, 0]]); // 亮核

  if (spiky) {
    // 十字衍射芒：沿水平/垂直的两条极细渐变线
    const spike = (angle: number) => {
      g.save();
      g.translate(half, half);
      g.rotate(angle);
      const grad = g.createLinearGradient(-half, 0, half, 0);
      grad.addColorStop(0, rgba(0));
      grad.addColorStop(0.5, rgba(0.5));
      grad.addColorStop(1, rgba(0));
      g.fillStyle = grad;
      g.fillRect(-half, -0.7, size, 1.4);
      g.restore();
    };
    spike(0);
    spike(Math.PI / 2);
  }
  return c;
}

/* ===== 精灵缓存（模块级，跨分钟重建复用） ===== */

/** 星光精灵按「色温|是否带衍射芒」缓存：星图每分钟重建时不再重复生成渐变精灵 */
const STAR_SPRITE_CACHE = new Map<string, HTMLCanvasElement>();

function starSpriteFor(color: Rgb, spiky: boolean): HTMLCanvasElement {
  const key = `${color.join(",")}|${spiky ? 1 : 0}`;
  let s = STAR_SPRITE_CACHE.get(key);
  if (!s) {
    s = makeStarSprite(color, spiky);
    STAR_SPRITE_CACHE.set(key, s);
  }
  return s;
}

/**
 * 银河星团精灵：色温量化成若干档，每档只生成一次径向渐变精灵。
 * 绘制时按角半径缩放 drawImage、按亮度调 globalAlpha，
 * 把每次重建的数百次 createRadialGradient 降为一次性的精灵生成。
 */
const CLUMP_COOL_LEVELS = 8;
const CLUMP_SPRITE_SIZE = 128;
const CLUMP_SPRITES: HTMLCanvasElement[] = [];

/** 固定种子的多尺度云纹只在精灵首次创建时计算，重绘只做 drawImage。 */
function cloudTexture(canvas: HTMLCanvasElement, seed: number): void {
  const ctx = canvas.getContext("2d")!;
  const size = canvas.width;
  const pixels = ctx.getImageData(0, 0, size, size);
  const rand = mulberry32(seed);
  const noise = new Float32Array(size * size);
  for (const [cells, weight] of [[4, 0.5], [9, 0.28], [21, 0.15], [47, 0.07]]) {
    const stride = cells + 1;
    const grid = Float32Array.from({ length: stride * stride }, () => rand());
    for (let y = 0; y < size; y++) {
      const gy = y / size * cells;
      const iy = Math.floor(gy);
      const fy = gy - iy;
      const ty = fy * fy * (3 - 2 * fy);
      for (let x = 0; x < size; x++) {
        const gx = x / size * cells;
        const ix = Math.floor(gx);
        const fx = gx - ix;
        const tx = fx * fx * (3 - 2 * fx);
        const a = grid[iy * stride + ix] * (1 - tx) + grid[iy * stride + ix + 1] * tx;
        const b = grid[(iy + 1) * stride + ix] * (1 - tx) + grid[(iy + 1) * stride + ix + 1] * tx;
        noise[y * size + x] += (a * (1 - ty) + b * ty) * weight;
      }
    }
  }
  for (let i = 0; i < noise.length; i++) {
    pixels.data[i * 4 + 3] *= Math.min(1, 0.08 + noise[i] ** 2 * 2.5);
  }
  ctx.putImageData(pixels, 0, 0);
}

/** 径向渐变圆盘：中心实、边缘透，银河团块与银心辉光共用的软画笔。 */
function makeDiscSprite(rgb: Rgb, coreStop: number): HTMLCanvasElement {
  const half = CLUMP_SPRITE_SIZE / 2;
  const [r, g, b] = rgb;
  const c = document.createElement("canvas");
  c.width = CLUMP_SPRITE_SIZE;
  c.height = CLUMP_SPRITE_SIZE;
  const ctx = c.getContext("2d")!;
  const grad = ctx.createRadialGradient(half, half, 0, half, half, half);
  grad.addColorStop(0, `rgba(${r},${g},${b},1)`);
  grad.addColorStop(coreStop, `rgba(${r},${g},${b},0.55)`);
  grad.addColorStop(1, `rgba(${r},${g},${b},0)`);
  ctx.fillStyle = grad;
  ctx.fillRect(0, 0, CLUMP_SPRITE_SIZE, CLUMP_SPRITE_SIZE);
  return c;
}

function clumpSpriteFor(level: number): HTMLCanvasElement {
  let s = CLUMP_SPRITES[level];
  if (s) return s;
  // 颜色混合：清透银白 ↔ 冷蓝星云
  const warm: Rgb = [165, 190, 225];
  const cool: Rgb = [95, 160, 221];
  const t = level / (CLUMP_COOL_LEVELS - 1);
  s = makeDiscSprite([
    Math.round(warm[0] + (cool[0] - warm[0]) * t),
    Math.round(warm[1] + (cool[1] - warm[1]) * t),
    Math.round(warm[2] + (cool[2] - warm[2]) * t),
  ], 0.45);
  cloudTexture(s, 8191 + level * 137);
  CLUMP_SPRITES[level] = s;
  return s;
}

/** 银心（核球）：老年恒星群的积分光是琥珀黄而非蓝白，中心也要更实一点才像核球。 */
let coreSprite: HTMLCanvasElement | null = null;
function galacticCoreSprite(): HTMLCanvasElement {
  if (!coreSprite) {
    coreSprite = makeDiscSprite([245, 224, 191], 0.3);
    cloudTexture(coreSprite, 27182);
  }
  return coreSprite;
}

/* ===== 主题适配 ===== */

function luminanceOf(color: string): number | null {
  const s = color.trim();
  let r: number, g: number, b: number;
  const hex = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(s);
  if (hex) {
    let h = hex[1];
    if (h.length === 3)
      h = h
        .split("")
        .map((c) => c + c)
        .join("");
    r = parseInt(h.slice(0, 2), 16);
    g = parseInt(h.slice(2, 4), 16);
    b = parseInt(h.slice(4, 6), 16);
  } else {
    const m = /^rgba?\(\s*(\d+)[,\s]+(\d+)[,\s]+(\d+)/i.exec(s);
    if (!m) return null;
    r = +m[1];
    g = +m[2];
    b = +m[3];
  }
  return (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255;
}

/* ===== 主绘制 ===== */

export function paintStarMap(
  ctx: CanvasRenderingContext2D,
  width: number,
  height: number,
  theme: Pick<BackdropTheme, "bg" | "atlas">,
  now: number,
): SkyFrame | undefined {
  if (width < 80 || height < 80) return;
  const lum = luminanceOf(theme.bg);
  // 仅暗色主题绘制星图：浅色主题直接跳过，零开销也避免任何视觉噪声
  if (lum != null && lum >= 0.5) return;

  const proj = makeProjection(width, height, now);
  const margin = 48;
  // 圆形物体的可见性：整体外接盒与视场求交，不能只看左上/右下两个角（大团会误判为不可见）。
  const inView = (x: number, y: number, r = 0) =>
    x + r >= -margin && x - r <= width + margin && y + r >= -margin && y - r <= height + margin;

  // ── 银河（最底层）：低分云气层 + screen 叠加 ────────────────────────────
  // 云纹层最长边限制为 960px（最多约 3.5MiB），不随屏幕 DPR 增长。
  {
    const scale = Math.min(0.65, 960 / Math.max(width, height));
    const lw = Math.max(2, Math.round(width * scale));
    const lh = Math.max(2, Math.round(height * scale));
    if (!milkyLayer || milkyLayer.width !== lw || milkyLayer.height !== lh) {
      milkyLayer = document.createElement("canvas");
      milkyLayer.width = lw;
      milkyLayer.height = lh;
    }
    const m = milkyLayer.getContext("2d")!;
    m.clearRect(0, 0, lw, lh);
    for (const c of MILKY_CLUMPS) {
      const { x, y, s } = project(proj, c);
      const r = proj.s * c.size * D2R * 1.5 * s;
      if (!inView(x, y, r)) continue;
      const level = Math.min(
        CLUMP_COOL_LEVELS - 1,
        Math.round(c.cool * (CLUMP_COOL_LEVELS - 1)),
      );
      // 大团按面积摊薄，避免大光斑压过星野
      m.globalAlpha = 0.2 * c.b * (7 / (4 + c.size));
      m.drawImage(clumpSpriteFor(level), (x - r) * scale, (y - r) * scale, r * 2 * scale, r * 2 * scale);
    }
    // 银心辉光：暖色大团一次点亮
    {
      const { x, y, s } = project(proj, GALACTIC_CORE);
      const r = proj.s * 13 * D2R * 1.5 * s;
      if (inView(x, y, r)) {
        m.globalAlpha = 0.32;
        m.drawImage(galacticCoreSprite(), (x - r) * scale, (y - r) * scale, r * 2 * scale, r * 2 * scale);
      }
    }
    // 大裂谷：擦除银道面上的细长暗带，银河出现分叉
    m.globalCompositeOperation = "destination-out";
    for (const c of RIFT_CLUMPS) {
      const { x, y, s } = project(proj, c);
      const r = proj.s * c.size * D2R * s;
      if (!inView(x, y, r)) continue;
      m.globalAlpha = 0.65;
      m.drawImage(clumpSpriteFor(0), (x - r) * scale, (y - r) * scale, r * 2 * scale, r * 2 * scale);
    }
    m.globalCompositeOperation = "source-over";
    m.globalAlpha = 1;
    ctx.save();
    ctx.globalCompositeOperation = "screen";
    ctx.globalAlpha = theme.atlas ? 0.78 : 0.49;
    ctx.drawImage(milkyLayer, 0, 0, lw, lh, 0, 0, width, height);
    ctx.restore();
  }

  if (theme.atlas) paintGrid(ctx, proj, width, height);

  // 每颗星每帧只投影一次，包括同时出现在多个星座折线中的公共端点。
  const points = STARS.map(star => project(proj, star));
  ctx.save();
  ctx.lineWidth = .85;
  const outlines = new Map<number, SkyFigure>();
  for (const figure of FIGURES) {
    // 观星时只需高亮这一帧的折线，无需在鼠标移动时重画背景。
    let pathData = "";
    ctx.strokeStyle = "#a8cff1";
    ctx.globalAlpha = (theme.atlas ? 1 : .5) * [0, .37, .21, .11][figure.rank];
    for (const path of figure.paths) {
      ctx.beginPath();
      for (let i = 1; i < path.length; i++) {
        const a = points[path[i - 1]], b = points[path[i]];
        if (!inView(a.x, a.y) && !inView(b.x, b.y)) continue;
        ctx.moveTo(a.x, a.y);
        ctx.lineTo(b.x, b.y);
        if (theme.atlas) {
          pathData += `M${a.x.toFixed(1)} ${a.y.toFixed(1)}L${b.x.toFixed(1)} ${b.y.toFixed(1)}`;
        }
      }
      ctx.stroke();
      // 大熊座第一条路径恰好是北斗七星，单独展示这个常用星群。
      if (pathData && figure.id === "UMa" && path === figure.paths[0]) {
        const dipper = { name: "北斗七星", path: pathData };
        for (const i of path) outlines.set(i, dipper);
      }
    }
    if (pathData) {
      const outline = { name: figure.name, path: pathData };
      for (const i of figure.ids) if (!outlines.has(i)) outlines.set(i, outline);
    }
  }

  const stars: SkyStar[] = [];
  for (let i = 0; i < STARS.length; i++) {
    const { x, y } = points[i];
    if (!inView(x, y)) continue;
    const { name, mag, bv } = STARS[i];
    if (mag === null) continue;
    const tint = bv < 2 ? 0 : bv < 9 ? 1 : 2;
    if (mag > 4.2) {
      // 暗星保留疏密和亮度的差异，避免给数千颗星分别构造渐变。
      const flux = (6.2 - mag) / 2;
      ctx.globalAlpha = .22 + .46 * flux;
      ctx.fillStyle = ["#bcd8fb", "#eff6ff", "#ffe4c3"][tint];
      const d = .68 + flux * .53;
      ctx.fillRect(x - d / 2, y - d / 2, d, d);
    } else {
      const t = Math.min(1, (4.6 - mag) / 4.8);
      const r = .7 + t * 1.55;
      const glow = 3 + 18 * t * t;
      const sprite = starSpriteFor(STAR_COLORS[tint], mag < 2.3);
      ctx.globalAlpha = .42 + t * .5;
      ctx.drawImage(sprite, x - glow, y - glow, glow * 2, glow * 2);
      ctx.globalAlpha = .55 + t * .45;
      ctx.fillStyle = ["#d4e9ff", "#f8faff", "#ffdfad"][tint];
      ctx.beginPath();
      ctx.arc(x, y, r, 0, Math.PI * 2);
      ctx.fill();
      if (theme.atlas && (mag < 1 || name === "北极星")) {
        ctx.globalAlpha = .5;
        ctx.strokeStyle = "#dfc69b";
        ctx.beginPath();
        ctx.arc(x, y, 8, 0, Math.PI * 2);
        ctx.stroke();
      }
    }
    if (theme.atlas && name && x > ATLAS_RAIL && y > ATLAS_TITLE && x < width && y < height) {
      stars.push({ x, y, name, mag, figure: outlines.get(i) });
    }
  }
  ctx.restore();

  paintLabels(ctx, points, width, height, !!theme.atlas);
  if (theme.atlas) return { time: now, centerHours: proj.raC / D2R / 15, centerDec: CENTER_DEC, stars };
}

const STAR_COLORS: Rgb[] = [[152, 199, 255], [219, 235, 255], [255, 202, 133]];

/** 曲线与亮星使用同一个投影，金色天赤道上的长刻度间隔一小时赤经。 */
function paintGrid(ctx: CanvasRenderingContext2D, proj: Projection, w: number, h: number) {
  ctx.save();
  ctx.lineWidth = .75;
  ctx.strokeStyle = "rgba(151,193,226,.15)";
  const trace = (ra: number, dec: number, start: boolean) => {
    const { x, y } = project(proj, { ra, dec });
    if (start || x < -30 || x > w + 30 || y < -30 || y > h + 30) ctx.moveTo(x, y);
    else ctx.lineTo(x, y);
  };
  ctx.beginPath();
  for (let ra = 0; ra < 24; ra += 2) {
    for (let dec = -90; dec <= 90; dec += 2) trace(ra, dec, dec === -90);
  }
  for (let dec = -75; dec <= 75; dec += 15) {
    if (dec === 0) continue;
    for (let lon = 0; lon <= 360; lon += 2) trace(lon / 15, dec, lon === 0);
  }
  ctx.stroke();
  ctx.beginPath();
  ctx.strokeStyle = "rgba(222,195,144,.37)";
  ctx.fillStyle = "rgba(232,210,171,.62)";
  ctx.font = '10px "JetBrains Mono Variable", monospace';
  ctx.textAlign = "center";
  for (let lon = 0; lon <= 360; lon++) {
    const ra = lon / 15;
    const { x, y, s } = project(proj, { ra, dec: 0 });
    if (x < -25 || x > w + 25 || y < -25 || y > h + 25) {
      ctx.moveTo(x, y);
      continue;
    }
    if (lon === 0) ctx.moveTo(x, y);
    else ctx.lineTo(x, y);
    const major = lon % 15 === 0;
    const len = major ? 9 : lon % 5 === 0 ? 5 : 2.5;
    const below = (px: number) => project(proj, { ra, dec: -px / (s * proj.s * D2R) });
    const tick = below(len);
    ctx.lineTo(tick.x, tick.y);
    ctx.moveTo(x, y);
    if (major && lon !== 360) {
      const a = below(21);
      ctx.fillText(ra + "ʰ", a.x, a.y + 3);
    }
  }
  ctx.stroke();
  ctx.restore();
}

function paintLabels(
  ctx: CanvasRenderingContext2D,
  points: ReturnType<typeof project>[],
  width: number,
  height: number,
  atlas: boolean,
) {
  const labels: { x: number; y: number }[] = [];
  ctx.save();
  ctx.font = '12px "Songti SC", "Noto Serif CJK SC", "SimSun", serif';
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.letterSpacing = "2px";
  ctx.shadowColor = "#030a13";
  ctx.shadowBlur = 5;
  for (const { id, name, rank, ids, paths } of FIGURES) {
    if (rank > (atlas ? 2 : 1)) continue;
    const dipper = id === "UMa";
    const members = (dipper ? paths[0] : ids).map(i => points[i]);
    const visible = members.filter(p => p.x > ATLAS_RAIL && p.x < width && p.y > ATLAS_TITLE && p.y < height);
    if (visible.length < Math.max(2, members.length * .55)) continue;
    const x = visible.reduce((sum, p) => sum + p.x, 0) / visible.length;
    if (x < ATLAS_RAIL + 36 || x > width - 36) continue;
    if (!atlas && Math.abs(x - (width + ATLAS_RAIL) / 2) < 484) continue;
    const ys = visible.map(p => p.y);
    for (const y of [Math.max(...ys) + 20, Math.min(...ys) - 20]) {
      if (y < 74 || y > height - 18) continue;
      if (labels.some(p => Math.abs(p.x - x) < 89 && Math.abs(p.y - y) < 30)) continue;
      if (points.some((p, i) => Math.abs(p.x - x) < 32 && Math.abs(p.y - y) < 10 && (STARS[i].mag ?? 6) < 3.5)) continue;
      ctx.fillStyle = rank === 1 ? "rgba(198,217,233,.78)" : "rgba(178,202,227,.55)";
      ctx.fillText(dipper ? "北斗七星" : name, x, y);
      labels.push({ x, y });
      break;
    }
  }
  ctx.restore();
}
