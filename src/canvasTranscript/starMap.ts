import type { BackdropTheme } from "./base";

/**
 * 星图背景：按当前时间（格林尼治恒星时）旋转天球，绘制接近真实星空的效果。
 *
 * 真实感来自三个层次：
 * 1. 星光不是实心圆点——每颗星由「光晕 + 亮核 + 微弱十字芒」的离屏精灵合成，
 *    按星等以多尺度叠加（模拟大气弥散），并按温度上色（蓝白/白/暖黄）。
 * 2. 银河不是几条光带——沿银道面撒数百个大小不一、色温不同、明暗不一的星团，
 *    叠加出云气般的银河，银心方向（人马座）最亮最宽。
 * 3. 会话使用整片天空的实时投影；首页另取几幅局部投影，错开中央工作区。
 *
 * 绘制在会话背景缓存层（文字之下），投影为以当前子午线为中心的球面立体投影
 * （约 160° 广角视场），星空随真实时间自东向西漂移。
 */

const D2R = Math.PI / 180;
const ATLAS_RAIL = 52;
const ATLAS_TITLE = 44;

/* ===== 天体坐标数据 ===== */

interface Star {
  name?: string;
  ra: number; // 赤经，小时
  dec: number; // 赤纬，度
  mag: number; // 视星等
}

interface Constellation {
  /** 中文名 */
  name: string;
  /** 名称标注锚点（放在星群附近的空白处） */
  label: { ra: number; dec: number };
  stars: Star[];
  lines: Array<[number, number]>;
}

/** J2000 近似坐标，只取构成星座形状的亮星 */
const CONSTELLATIONS: Constellation[] = [
  {
    // 北斗七星（大熊座）
    name: "北斗七星",
    label: { ra: 12.2, dec: 51.5 },
    stars: [
      { ra: 11.06, dec: 61.75, mag: 1.8, name: "天枢" }, // Dubhe
      { ra: 11.03, dec: 56.38, mag: 2.4, name: "天璇" }, // Merak
      { ra: 11.9, dec: 53.69, mag: 2.4, name: "天玑" }, // Phecda
      { ra: 12.26, dec: 57.03, mag: 3.3, name: "天权" }, // Megrez
      { ra: 12.9, dec: 55.96, mag: 1.8, name: "玉衡" }, // Alioth
      { ra: 13.42, dec: 54.93, mag: 2.2, name: "开阳" }, // Mizar
      { ra: 13.79, dec: 49.31, mag: 1.9, name: "摇光" }, // Alkaid
    ],
    lines: [
      [0, 1], [1, 2], [2, 3], [3, 0], [3, 4], [4, 5], [5, 6],
    ],
  },
  {
    // 仙后座（W 形）
    name: "仙后座",
    label: { ra: 1.05, dec: 64.5 },
    stars: [
      { ra: 0.15, dec: 59.15, mag: 2.3, name: "王良一" }, // Caph
      { ra: 0.68, dec: 56.54, mag: 2.2, name: "王良四" }, // Schedar
      { ra: 0.95, dec: 60.72, mag: 2.5, name: "策" }, // Gamma Cas
      { ra: 1.43, dec: 60.24, mag: 2.7, name: "阁道三" }, // Ruchbah
      { ra: 1.91, dec: 63.67, mag: 3.4, name: "阁道二" }, // Segin
    ],
    lines: [
      [0, 1], [1, 2], [2, 3], [3, 4],
    ],
  },
  {
    // 猎户座
    name: "猎户座",
    label: { ra: 5.55, dec: 3.6 },
    stars: [
      { ra: 5.92, dec: 7.41, mag: 0.4, name: "参宿四" }, // Betelgeuse（红超巨星）
      { ra: 5.42, dec: 6.35, mag: 1.6, name: "参宿五" }, // Bellatrix
      { ra: 5.68, dec: -1.94, mag: 1.7, name: "参宿一" }, // Alnitak
      { ra: 5.6, dec: -1.2, mag: 1.7, name: "参宿二" }, // Alnilam
      { ra: 5.53, dec: -0.3, mag: 2.2, name: "参宿三" }, // Mintaka
      { ra: 5.8, dec: -9.67, mag: 2.1, name: "参宿六" }, // Saiph
      { ra: 5.24, dec: -8.2, mag: 0.1, name: "参宿七" }, // Rigel
    ],
    lines: [
      [0, 1], [0, 2], [1, 4], [2, 3], [3, 4], [2, 5], [4, 6], [5, 6],
    ],
  },
  {
    // 天鹅座（北十字）
    name: "天鹅座",
    label: { ra: 20.25, dec: 47.6 },
    stars: [
      { ra: 20.69, dec: 45.28, mag: 1.3, name: "天津四" }, // Deneb
      { ra: 20.62, dec: 40.26, mag: 2.2, name: "天津一" }, // Sadr
      { ra: 19.75, dec: 45.13, mag: 2.9, name: "天津二" }, // δ Cyg
      { ra: 20.77, dec: 33.97, mag: 2.5, name: "天津九" }, // ε Cyg
      { ra: 19.51, dec: 27.96, mag: 3.1, name: "辇道增七" }, // Albireo
    ],
    lines: [
      [0, 1], [1, 2], [1, 3], [1, 4],
    ],
  },
  {
    // 天蝎座
    name: "天蝎座",
    label: { ra: 16.35, dec: -21.3 },
    stars: [
      { ra: 16.09, dec: -19.81, mag: 2.6 }, // 房宿三 β Sco
      { ra: 16.0, dec: -22.62, mag: 2.3 }, // 房宿四 Dschubba
      { ra: 15.98, dec: -26.11, mag: 2.9 }, // 房宿一 π Sco
      { ra: 16.35, dec: -25.59, mag: 2.9 }, // 心宿一 σ Sco
      { ra: 16.49, dec: -26.43, mag: 1.1 }, // 心宿二 Antares（红超巨星）
      { ra: 16.6, dec: -28.22, mag: 2.8 }, // 心宿三 τ Sco
      { ra: 16.84, dec: -34.29, mag: 2.3 }, // 尾宿二 ε Sco
      { ra: 17.56, dec: -37.1, mag: 1.6 }, // 尾宿八 Shaula
      { ra: 17.51, dec: -37.3, mag: 2.7 }, // 尾宿九 Lesath
    ],
    lines: [
      [0, 1], [1, 2], [1, 3], [3, 4], [4, 5], [5, 6], [6, 7], [7, 8],
    ],
  },
  {
    // 狮子座（镰刀 + 三角）
    name: "狮子座",
    label: { ra: 10.55, dec: 27.8 },
    stars: [
      { ra: 9.76, dec: 23.77, mag: 3.0 }, // 轩辕九 ε Leo
      { ra: 9.88, dec: 26.01, mag: 3.9 }, // 轩辕十 μ Leo
      { ra: 10.22, dec: 23.42, mag: 3.4 }, // 轩辕十一 ζ Leo
      { ra: 10.33, dec: 19.84, mag: 2.1 }, // 轩辕十二 Algieba
      { ra: 10.14, dec: 11.97, mag: 1.4 }, // 轩辕十四 Regulus
      { ra: 11.24, dec: 15.43, mag: 3.3 }, // 西次相 θ Leo
      { ra: 11.24, dec: 20.53, mag: 2.6 }, // 西上相 Zosma
      { ra: 11.82, dec: 14.57, mag: 2.1 }, // 五帝座一 Denebola
    ],
    lines: [
      [0, 1], [1, 2], [2, 3], [3, 4], [4, 5], [5, 6], [6, 7], [7, 5],
    ],
  },
  {
    // 天琴座
    name: "天琴座",
    label: { ra: 18.55, dec: 41.5 },
    stars: [
      { ra: 18.62, dec: 38.78, mag: 0.0 }, // 织女星 Vega
      { ra: 18.74, dec: 33.67, mag: 4.0 }, // 织女二 ε Lyr
      { ra: 18.75, dec: 37.61, mag: 4.3 }, // 织女一 ζ Lyr
      { ra: 18.83, dec: 33.36, mag: 3.5 }, // 渐台二 Sheliak
      { ra: 18.98, dec: 32.69, mag: 3.2 }, // 渐台三 Sulafat
    ],
    lines: [
      [0, 2], [2, 4], [4, 3], [3, 1], [1, 2],
    ],
  },
  {
    // 天鹰座
    name: "天鹰座",
    label: { ra: 19.9, dec: 12.8 },
    stars: [
      { ra: 19.85, dec: 8.87, mag: 0.8 }, // 牛郎星 Altair
      { ra: 19.77, dec: 10.61, mag: 2.7 }, // 河鼓三 Tarazed
      { ra: 19.92, dec: 6.41, mag: 3.7 }, // 河鼓一 Alshain
    ],
    lines: [
      [1, 0], [0, 2],
    ],
  },
  {
    // 南十字座
    name: "南十字座",
    label: { ra: 12.45, dec: -55 },
    stars: [
      { ra: 12.44, dec: -63.1, mag: 0.8 }, // 十字架二 α Cru
      { ra: 12.79, dec: -59.69, mag: 1.3 }, // 十字架三 β Cru
      { ra: 12.52, dec: -57.11, mag: 1.6 }, // 十字架一 γ Cru
      { ra: 12.25, dec: -58.75, mag: 2.8 }, // 十字架四 δ Cru
    ],
    lines: [
      [0, 2], [1, 3],
    ],
  },
];

const POLARIS: Star = { ra: 2.53, dec: 89.26, mag: 2.0 };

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

/**
 * 大裂谷尘埃带的消光权重（0-1）：银心→天鹅一段沿银道的分子云把背后的星光挡掉。
 * 云气层用 destination-out 擦出暗带还不够——那层之上撒的银河带恒星也要同步变稀、
 * 变暗，裂谷才真的"没有星星"，而不是一块贴上去的暗斑。
 */
function dustCenter(l: number): number {
  return 1.6 * Math.sin(l * D2R * 3) + 0.7 * Math.sin(l * D2R * 11);
}

function dustLane(l: number, b: number): number {
  const lw = l > 180 ? l - 360 : l;
  if (lw < -20 || lw > 95) return 0;
  const along = Math.min(1, Math.min(lw + 20, 95 - lw) / 15); // 两端收口
  const center = dustCenter(lw);
  const width = 1.7 + 0.7 * (1 + Math.sin(lw * D2R * 7));
  const main = Math.exp(-(((b - center) / width) ** 2));
  const branch = 0.55 * Math.exp(-(((b - center - 4.5) / 1.6) ** 2));
  return along * Math.max(main, branch);
}

/** 银河带里的星场增强：沿银道多撒暗星，让"银河由无数恒星组成"的感觉出来 */
const MILKY_STARS: Star[] = (() => {
  const rand = mulberry32(778899);
  const stars: Star[] = [];
  const gauss = () => {
    const u = Math.max(rand(), 1e-9);
    return Math.sqrt(-2 * Math.log(u)) * Math.cos(2 * Math.PI * rand());
  };
  for (let attempt = 0; stars.length < 1800 && attempt < 9000; attempt++) {
    const l = rand() * 360;
    const width = 7 + 6 * Math.exp(-((dlFromCore(l) / 55) ** 2));
    const b = gauss() * width * 0.8;
    if (Math.abs(b) > width * 2) continue;
    const dust = dustLane(l, b);
    // 尘埃越厚恒星越暗，并按概率直接省掉一部分，接近真实星野的疏密不均。
    if (dust > 0.45 && rand() < dust) continue;
    const eq = galacticToEquatorial(l, b);
    stars.push({ ra: eq.ra, dec: eq.dec, mag: 4.2 + Math.sqrt(rand()) * 2.6 + dust * 1.6 });
  }
  return stars;
})();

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

/** 全天背景暗星 */
const FIELD_STARS: Star[] = (() => {
  const rand = mulberry32(20240521);
  const stars: Star[] = [];
  for (let i = 0; i < 1400; i++) {
    stars.push({
      ra: rand() * 24,
      // 等面积采样：赤纬必须按 asin 分布，直接均匀取赤纬会让天球极区在投影里堆成一团。
      dec: Math.asin(rand() * 2 - 1) / D2R,
      mag: 3.0 + rand() * 2.6,
    });
  }
  return stars;
})();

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
  const decC = 18 * D2R; // 中心赤纬固定在中北纬天空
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
  const k = (2 * p.s) / Math.max(denom, 0.02);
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
  const warm: Rgb = [230, 232, 240];
  const cool: Rgb = [196, 214, 242];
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

/** 星光色温：随机分配蓝白/白/暖黄，真实星野的颜色分布 */
function starTint(rand: number): Rgb {
  if (rand < 0.3) return [198, 214, 255]; // 蓝白（B/A 型）
  if (rand < 0.62) return [240, 244, 255]; // 白（F/G 型）
  return [255, 228, 196]; // 暖黄（K/M 型）
}

/* ===== 主绘制 ===== */

export function paintStarMap(
  ctx: CanvasRenderingContext2D,
  width: number,
  height: number,
  theme: Pick<BackdropTheme, "bg" | "atlas">,
  now: number,
): void {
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
    ctx.globalAlpha = theme.atlas ? 0.32 : 0.56;
    ctx.drawImage(milkyLayer, 0, 0, lw, lh, 0, 0, width, height);
    ctx.restore();
  }

  // 亮星带衍射芒、暗星不带；两种各三套色温（精灵缓存见模块级 starSpriteFor）
  const drawStar = (star: Star, boost = 0) => {
    const { x, y } = project(proj, star);
    if (!inView(x, y)) return;
    // 星等 → 亮度/尺寸：非线性，亮星差异拉开
    const t = Math.max(0, Math.min(1, (5.6 - star.mag) / 5.6));
    const size = 3 + 17 * t * t; // 3-20px 的精灵
    const alpha = Math.min(1, 0.22 + 0.78 * t * t + boost);
    const bright = star.mag <= 2.3;
    // 已知红超巨星固定暖色，其余按随机色温
    const isWarmGiant =
      Math.abs(star.ra - 5.92) < 0.05 || Math.abs(star.ra - 16.49) < 0.05; // 参宿四 / 心宿二
    // 色温由天体坐标决定，星星进出视口不会使其他恒星突然变色。
    const tint = Math.abs(Math.sin(star.ra * 127.1 + star.dec * 311.7) * 43758.5453) % 1;
    const color: Rgb = isWarmGiant ? [255, 206, 160] : starTint(tint);
    if (star.mag > 5) {
      const flux = 10 ** (-0.4 * (star.mag - 5));
      ctx.globalAlpha = 0.28 * flux;
      ctx.fillStyle = `rgb(${color.join(",")})`;
      ctx.fillRect(x - 0.35, y - 0.35, 0.7, 0.7);
      ctx.globalAlpha = 1;
      return;
    }
    const sprite = starSpriteFor(color, bright);
    ctx.globalAlpha = alpha;
    ctx.drawImage(sprite, x - size / 2, y - size / 2, size, size);
    ctx.globalAlpha = 1;
  };

  // 会话维持原有暗星数量，首页启用完整星场。
  const fieldCount = theme.atlas ? FIELD_STARS.length : 360;
  for (let i = 0; i < fieldCount; i++) drawStar(FIELD_STARS[i], theme.atlas ? 0.14 : -0.04);
  for (const s of MILKY_STARS) drawStar(s);

  if (theme.atlas) {
    paintAtlas(ctx, width, height, proj.raC);
    return;
  }

  // ── 星座连线：极细清透的结构暗示 ────────────────────────────────────────
  ctx.strokeStyle = "rgba(208,222,248,0.13)";
  ctx.lineWidth = 0.85;
  for (const con of CONSTELLATIONS) {
    const pts = con.stars.map((s) => project(proj, s));
    ctx.beginPath();
    for (const [a, b] of con.lines) {
      const p = pts[a];
      const q = pts[b];
      if (!inView(p.x, p.y) && !inView(q.x, q.y)) continue;
      ctx.moveTo(p.x, p.y);
      ctx.lineTo(q.x, q.y);
    }
    ctx.stroke();
  }

  // ── 星座主星（压在连线之上）─────────────────────────────────────────────
  for (const con of CONSTELLATIONS) {
    for (const s of con.stars) drawStar(s, 0.12);
  }
  drawStar(POLARIS, 0.18);

  // ── 星座名称：最后压在所有星点之上，不被云气与亮星盖住 ────────────────
  {
    ctx.font =
      '500 10.5px "Inter Variable","Segoe UI","Microsoft YaHei UI","PingFang SC",system-ui,sans-serif';
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    // 字形下方垫一层紧贴的暗色柔影：银河亮区的雾气冲不淡字，
    // 又比在整块区域压一层暗板自然。
    ctx.shadowColor = "rgba(10,12,16,0.9)";
    ctx.shadowBlur = 5;
    ctx.fillStyle = "rgba(216,228,250,0.44)";
    const spaced = ctx as CanvasRenderingContext2D & { letterSpacing?: string };
    if (spaced.letterSpacing !== undefined) spaced.letterSpacing = "2px";
    for (const con of CONSTELLATIONS) {
      const { x, y } = project(proj, con.label);
      // 会话正文下面只留星点，避免标注与消息文字重叠。
      if (!inView(x, y) || Math.abs(x - (width + ATLAS_RAIL) / 2) < 484) continue;
      ctx.fillText(con.name, x, y);
    }
    if (spaced.letterSpacing !== undefined) spaced.letterSpacing = "0px";
    ctx.shadowColor = "transparent";
    ctx.shadowBlur = 0;
  }
}

/** 首页星图。中心是按恒星时转动的 24 小时时环，四周的局部星图单独取景，
 *  保留各自的球面投影和星等差异，让用户编辑草稿时星座和文字始终错开。 */
function paintAtlas(ctx: CanvasRenderingContext2D, w: number, h: number, sidereal: number) {
  // 只占用侧栏和标题栏之外的画面；首页中央的列最大宽度为 820px。
  const width = w - ATLAS_RAIL;
  const height = h - ATLAS_TITLE;
  const cx = ATLAS_RAIL + width / 2;
  const cy = ATLAS_TITLE + height / 2;
  const r = Math.max(width, height) * .49;
  ctx.save();
  ctx.translate(cx, cy);
  ctx.lineWidth = .8;
  ctx.strokeStyle = "rgba(148,188,217,.116)";
  for (const ratio of [.59, .78, .94, 1, 1.015, 1.22]) {
    ctx.beginPath();
    ctx.arc(0, 0, r * ratio, 0, Math.PI * 2);
    ctx.stroke();
  }
  // 指向天极的经线和时环。只旋转刻度位置，时标保持正立。
  ctx.font = '10px "JetBrains Mono Variable", monospace';
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillStyle = "rgba(221,201,164,.54)";
  ctx.beginPath();
  for (let i = 0; i < 360; i++) {
    const a = i * D2R - sidereal;
    const x = Math.sin(a);
    const y = -Math.cos(a);
    const major = i % 15 === 0;
    const len = major ? 13 : i % 5 === 0 ? 8 : 4;
    ctx.moveTo(x * (r - len), y * (r - len));
    ctx.lineTo(x * r, y * r);
    if (major) {
      ctx.fillText(`${i / 15}ʰ`, x * (r - 26), y * (r - 26));
    }
  }
  ctx.strokeStyle = "rgba(222,195,144,.39)";
  ctx.stroke();
  ctx.beginPath();
  for (let i = 0; i < 24; i++) {
    const a = i * Math.PI / 12 - sidereal;
    const x = r * Math.sin(a);
    const y = -r * Math.cos(a);
    ctx.moveTo(x * .52, y * .52);
    ctx.lineTo(x * .94, y * .94);
    ctx.moveTo(x * 1.015, y * 1.015);
    ctx.lineTo(x * 1.45, y * 1.45);
  }
  ctx.strokeStyle = "rgba(148,188,217,.076)";
  ctx.stroke();
  ctx.restore();

  for (const plate of atlasLayout(w, h)) drawPlate(ctx, plate);
}

/** 星点绘制和悬停提示共享同一套像素坐标，不需要在鼠标移动时扫描或重画 Canvas。 */
export function atlasLayout(w: number, h: number) {
  const width = w - ATLAS_RAIL;
  const height = h - ATLAS_TITLE;
  const margin = (width - 820) / 2;
  if (margin >= 150 && height >= 520) {
    const size = Math.min(285, margin * .78, height * .3);
    const inset = margin * .54;
    const top = ATLAS_TITLE + height * .255;
    const bottom = ATLAS_TITLE + height * .71;
    return [
      projectPlate("北斗七星", ATLAS_RAIL + inset, top, size, -7),
      projectPlate("猎户座", w - inset, top + size * .26, size * .88, 18),
      projectPlate("仙后座", ATLAS_RAIL + inset, bottom, size * .66, -15),
      projectPlate("天鹅座", w - inset, bottom, size * .75, -20),
    ];
  }
  if (width >= 550 && height >= 400) {
    // 窄窗不在输入框后画星座，改在字标两侧横排，以给右上角主题切换留出空间。
    const size = Math.min(180, width * .17, (height - 300) * .39 + 48);
    const y = ATLAS_TITLE + Math.max(85, Math.min(146, height * .19));
    return [
      projectPlate("北斗七星", ATLAS_RAIL + width * .16, y, size, 5, false),
      projectPlate("仙后座", w - width * .16, y + 5, size * .82, -18, false),
    ];
  }
  return [];
}

function projectPlate(
  name: string,
  cx: number,
  cy: number,
  size: number,
  tilt: number,
  label = true,
) {
  const con = CONSTELLATIONS.find(c => c.name === name)!;
  const dec = con.label.dec * D2R;
  const proj = { cx: 0, cy: 0, s: 1, raC: con.label.ra * 15 * D2R, sinC: Math.sin(dec), cosC: Math.cos(dec) };
  const cos = Math.cos(tilt * D2R), sin = Math.sin(tilt * D2R);
  const points = con.stars.map(star => {
    const { x, y } = project(proj, star);
    return { x: -x * cos - y * sin, y: -x * sin + y * cos, mag: star.mag, name: star.name };
  });
  const xs = points.map(p => p.x), ys = points.map(p => p.y);
  const x0 = Math.min(...xs), y0 = Math.min(...ys);
  const width = Math.max(...xs) - x0, height = Math.max(...ys) - y0;
  const scale = size / Math.max(width, height);
  for (const p of points) {
    p.x = cx + (p.x - x0 - width / 2) * scale;
    p.y = cy + (p.y - y0 - height / 2) * scale;
  }
  return { points, con, cx, labelY: label ? cy + height * scale / 2 + 27 : null };
}

function drawPlate(ctx: CanvasRenderingContext2D, plate: ReturnType<typeof projectPlate>) {
  const { points, con, cx, labelY } = plate;
  ctx.save();
  ctx.beginPath();
  for (const [i, j] of con.lines) {
    ctx.moveTo(points[i].x, points[i].y);
    ctx.lineTo(points[j].x, points[j].y);
  }
  ctx.lineWidth = .85;
  ctx.strokeStyle = "rgba(162,203,234,.53)";
  ctx.stroke();

  const primary = points.reduce((a, b) => a.mag <= b.mag ? a : b);
  for (const p of points) {
    const { x, y, mag } = p;
    const radius = (4.6 - mag) * .43 + .56;
    const main = p === primary;
    const sprite = starSpriteFor(main ? [255,218,155] : [170,206,245], true);
    const bloom = main ? 22 : radius * 6;
    ctx.globalAlpha = main ? .85 : .6;
    ctx.drawImage(sprite, x - bloom, y - bloom, bloom * 2, bloom * 2);
    ctx.globalAlpha = 1;
    ctx.fillStyle = main ? "#fff3d4" : "#d0e6f8";
    ctx.beginPath();
    ctx.arc(x, y, radius, 0, Math.PI * 2);
    ctx.fill();
    if (main) {
      ctx.strokeStyle = "rgba(233,206,156,.55)";
      ctx.beginPath();
      ctx.arc(x, y, 8, 0, Math.PI * 2);
      ctx.stroke();
    }
  }
  if (labelY !== null) {
    ctx.textAlign = "center";
    ctx.font = '12px "Songti SC", "Noto Serif CJK SC", "SimSun", serif';
    ctx.letterSpacing = "3px";
    ctx.fillStyle = "rgba(198,215,230,.76)";
    ctx.fillText(con.name, cx, labelY);
  }
  ctx.restore();
}
