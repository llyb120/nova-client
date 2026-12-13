import nyankoBranchUrl from "./assets/nyanko-light-branch.webp";
import nyankoChimeUrl from "./assets/nyanko-light-chime.webp";
import nyankoTanzakuUrl from "./assets/nyanko-light-tanzaku.webp";
import { createConanWebglController, type ConanWebglController } from "./conanWebglBackdrop";
import { isWindowResizing, WINDOW_RESIZE_SETTLE_MS } from "./windowResize";

/**
 * 历史与奇谭主题实时动态光影画布引擎（每套皮肤各自拥有独立物理与气质，绝不重样）：
 * - zhaolie-dark（烈火玄曜 · 其志烈烈）：底部破晓微光晕 + 羽化上升热流 + 细碎微升星火星尘
 * - zhaolie-light（晨曦昭明 · 其德昭昭）：右上暖金旭日辉光 + 左下清朗青岚 + 斜向晨曦丁达尔光束 + 四芒星微尘
 * - gujian-light（故剑 · 缣帛素诏）：右侧 3D 翻转微闪的汉简鎏金箔微粒 + 极轻袅娜篆烟轻岚
 * - nanyuan-light（南园 · 烟雨少陵）：自右上花枝微风慢落的半透明海棠绯花瓣 + 极细腻斜织青岚烟雨丝
 * - nyanko-light（友人帐 · 晴日老师）：纯自然柔缓夏风驱动的三级物理摇曳（青枫树枝 + 玻璃风铃 + 28 片 S 波短册）+ 绿荫光斑 + 归名和纸页
 * - nyanko-dark（友人帐 · 妖狐大斑）：古石灯笼暖烛微光 + 斑金眸微辉 + 李萨如漫游呼吸森萤 + 银青妖力流光绸带 + 幽夜归名纸页
 * - kid-dark（基德 · 月下の奇術師）：GPU WebGL 双层 3D 披风错层翻卷 + 碎发与西装下摆同风场联动 + 明月光晕 + 夜雾 + 探照灯 + 飞牌与白鸽落羽
 * - haibara-light（灰原哀 · 霁雪初晴）：GPU WebGL 三层 Live2D 分离短发 + 白大褂与百褶裙独立开合 + 雪枝瓶花弧摆 + 初晴棱光 + 细雪与冬花瓣
 *
 * 性能护栏：仅在以上 8 套动态主题激活且窗口可见时运行动画，切走主题立即停止 RAF 并释放画布像素；
 * 遵循 prefers-reduced-motion（开启减弱动态效果时仅绘制单帧静景）。
 */

export type AmbientBackdropMode =
  | "zhaolie-dark"
  | "zhaolie-light"
  | "gujian-light"
  | "nanyuan-light"
  | "nyanko-light"
  | "nyanko-dark"
  | "kid-dark"
  | "haibara-light";

interface EmberParticle {
  x: number;
  y: number;
  r: number;
  vy: number;
  vx: number;
  swayAmp: number;
  swayFreq: number;
  phase: number;
  flickerFreq: number;
  warmth: number;
  streak: number;
}

interface MorningBeam {
  ox: number;
  oy: number;
  angle: number;
  width: number;
  length: number;
  alpha: number;
  speed: number;
  phase: number;
  tint: "gold" | "warm" | "sun" | "rose";
}

interface MorningMote {
  x: number;
  y: number;
  r: number;
  vx: number;
  vy: number;
  phase: number;
  pulseFreq: number;
  warm: number;
  glint: boolean;
}

interface GoldLeafFlake {
  x: number;
  y: number;
  w: number;
  h: number;
  vx: number;
  vy: number;
  rot: number;
  vRot: number;
  tumbleFreq: number;
  phase: number;
  cinnabar: boolean;
}

interface BegoniaPetal {
  x: number;
  y: number;
  size: number;
  vx: number;
  vy: number;
  swayAmp: number;
  swayFreq: number;
  rot: number;
  vRot: number;
  flipFreq: number;
  phase: number;
  tint: number;
}

interface DrizzleStreak {
  x: number;
  y: number;
  len: number;
  speed: number;
  alpha: number;
  phase: number;
}

interface KomorebiBokeh {
  x: number;
  y: number;
  r: number;
  phase: number;
  freq: number;
  swayAmp: number;
  tint: number;
}

interface NameSlip {
  x: number;
  y: number;
  w: number;
  h: number;
  vx: number;
  vy: number;
  rot: number;
  vRot: number;
  curlFreq: number;
  swayFreq: number;
  phase: number;
  glyphSeed: number;
}

interface MapleLeaf {
  x: number;
  y: number;
  size: number;
  vx: number;
  vy: number;
  rot: number;
  vRot: number;
  flipFreq: number;
  phase: number;
  warm: boolean;
}

interface ForestFirefly {
  cx: number;
  cy: number;
  ax: number;
  ay: number;
  fx: number;
  fy: number;
  px: number;
  py: number;
  r: number;
  pulseFreq: number;
  pulsePhase: number;
  gold: boolean;
  crimson: boolean;
}

interface ChimeRing {
  x: number;
  y: number;
  r: number;
  maxR: number;
  alpha: number;
}

interface KidPlayingCard {
  x: number;
  y: number;
  vx: number;
  vy: number;
  w: number;
  h: number;
  rot: number;
  vRot: number;
  flipFreq: number;
  swayFreq: number;
  phase: number;
  suit: 0 | 1 | 2 | 3; // 0=spade, 1=diamond, 2=heart, 3=club
}

interface KidFeather {
  x: number;
  y: number;
  len: number;
  vx: number;
  vy: number;
  swayAmp: number;
  swayFreq: number;
  rot: number;
  phase: number;
}

interface KidSparkle {
  x: number;
  y: number;
  r: number;
  pulseFreq: number;
  phase: number;
  tint: 0 | 1 | 2; // 0=silver, 1=cobalt, 2=crimson
}

interface HaibaraSnowflake {
  x: number;
  y: number;
  r: number;
  vx: number;
  vy: number;
  swayAmp: number;
  swayFreq: number;
  rot: number;
  vRot: number;
  phase: number;
  tint: 0 | 1 | 2; // 0=ice-blue, 1=iris-violet, 2=snow-white
}

interface HaibaraIceMote {
  x: number;
  y: number;
  r: number;
  vx: number;
  vy: number;
  pulseFreq: number;
  phase: number;
  prism: boolean;
}

interface HaibaraPetal {
  x: number;
  y: number;
  size: number;
  vx: number;
  vy: number;
  swayAmp: number;
  swayFreq: number;
  rot: number;
  vRot: number;
  flipFreq: number;
  phase: number;
}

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

const BEAMS: readonly MorningBeam[] = [
  { ox: 0.98, oy: -0.05, angle: 2.34, width: 0.14, length: 1.16, alpha: 0.23, speed: 0.28, phase: 0.0, tint: "gold" },
  { ox: 1.03, oy: 0.06, angle: 2.5, width: 0.19, length: 1.22, alpha: 0.19, speed: 0.21, phase: 1.6, tint: "warm" },
  { ox: 0.86, oy: -0.08, angle: 2.22, width: 0.11, length: 1.08, alpha: 0.2, speed: 0.33, phase: 3.0, tint: "sun" },
  { ox: 1.05, oy: 0.22, angle: 2.64, width: 0.16, length: 1.06, alpha: 0.16, speed: 0.19, phase: 4.3, tint: "rose" },
  { ox: 0.72, oy: -0.1, angle: 2.13, width: 0.1, length: 0.96, alpha: 0.15, speed: 0.26, phase: 2.2, tint: "gold" },
  { ox: 0.93, oy: -0.03, angle: 2.41, width: 0.065, length: 1.24, alpha: 0.27, speed: 0.37, phase: 5.1, tint: "sun" },
  { ox: 0.8, oy: -0.06, angle: 2.28, width: 0.055, length: 1.12, alpha: 0.24, speed: 0.31, phase: 0.9, tint: "rose" },
];

const MIN_FRAME_MS = 25; // ~40fps 上限，兼顾丝滑飘动与极低桌面功耗

export function mountZhaolieBackdrop(
  canvas: HTMLCanvasElement,
  conanGlCanvas?: HTMLCanvasElement | null,
): () => void {
  const rand = mulberry32(2210406);

  const embers: EmberParticle[] = Array.from({ length: 56 }, (_, i) => {
    const flankBias =
      i % 3 === 0
        ? 0.62 + rand() * 0.36
        : i % 3 === 1
          ? 0.04 + rand() * 0.34
          : 0.12 + rand() * 0.84;
    return {
      x: flankBias,
      y: 0.24 + rand() * 0.8,
      r: 0.85 + Math.pow(rand(), 1.9) * 2.1,
      vy: 0.011 + rand() * 0.022,
      vx: 0.002 + rand() * 0.008,
      swayAmp: 0.006 + rand() * 0.014,
      swayFreq: 0.45 + rand() * 0.85,
      phase: rand() * Math.PI * 2,
      flickerFreq: 1.4 + rand() * 2.4,
      warmth: rand(),
      streak: rand() > 0.72 ? 5 + rand() * 9 : 0,
    };
  });

  const motes: MorningMote[] = Array.from({ length: 50 }, (_, i) => ({
    x: 0.28 + rand() * 0.71,
    y: 0.03 + rand() * 0.9,
    r: 1.3 + Math.pow(rand(), 1.5) * 3.1,
    vx: -0.006 - rand() * 0.01,
    vy: 0.003 + rand() * 0.008,
    phase: rand() * Math.PI * 2,
    pulseFreq: 0.85 + rand() * 1.4,
    warm: rand(),
    glint: i % 4 === 0,
  }));

  // 故剑 · 缣帛素诏：右侧翻转微闪的汉简鎏金箔微粒（避开左侧 24% 侧栏与中庭）
  const goldFlakes: GoldLeafFlake[] = Array.from({ length: 34 }, (_, i) => ({
    x: 0.54 + rand() * 0.44,
    y: 0.08 + rand() * 0.86,
    w: 2.2 + rand() * 3.6,
    h: 1.3 + rand() * 2.1,
    vx: -0.003 + rand() * 0.006,
    vy: -0.006 - rand() * 0.011,
    rot: rand() * Math.PI * 2,
    vRot: (rand() - 0.5) * 0.65,
    tumbleFreq: 0.9 + rand() * 1.8,
    phase: rand() * Math.PI * 2,
    cinnabar: i % 7 === 0,
  }));

  // 南园 · 烟雨少陵：自右上花枝缓缓飘落的海棠绯花瓣 + 极细斜织烟雨丝
  const petals: BegoniaPetal[] = Array.from({ length: 14 }, () => ({
    x: 0.60 + rand() * 0.39,
    y: 0.08 + rand() * 0.82,
    size: 4.5 + rand() * 4.2,
    vx: -0.011 - rand() * 0.012,
    vy: 0.014 + rand() * 0.016,
    swayAmp: 0.012 + rand() * 0.014,
    swayFreq: 0.65 + rand() * 0.75,
    rot: rand() * Math.PI * 2,
    vRot: (rand() - 0.5) * 0.9,
    flipFreq: 1.0 + rand() * 1.4,
    phase: rand() * Math.PI * 2,
    tint: rand(),
  }));

  const drizzles: DrizzleStreak[] = Array.from({ length: 28 }, () => ({
    x: 0.56 + rand() * 0.44,
    y: rand(),
    len: 26 + rand() * 36,
    speed: 0.18 + rand() * 0.16,
    alpha: 0.075 + rand() * 0.09,
    phase: rand() * Math.PI * 2,
  }));

  // 夏目友人帐 · 晴日老师 / 妖狐大斑专属粒子池
  const bokehs: KomorebiBokeh[] = Array.from({ length: 10 }, (_, i) => ({
    x: 0.58 + rand() * 0.40,
    y: 0.03 + rand() * 0.56,
    r: 22 + rand() * 48,
    phase: rand() * Math.PI * 2,
    freq: 0.35 + rand() * 0.42,
    swayAmp: 0.008 + rand() * 0.011,
    tint: i % 3,
  }));

  const nameSlips: NameSlip[] = Array.from({ length: 7 }, (_, i) => ({
    x: 0.60 + rand() * 0.36,
    y: 0.14 + rand() * 0.42,
    w: 12 + rand() * 4.5,
    h: 42 + rand() * 16,
    vx: -0.005 + rand() * 0.010,
    vy: -0.011 - rand() * 0.012,
    rot: -0.42 + rand() * 0.84,
    vRot: (rand() - 0.5) * 0.32,
    curlFreq: 0.78 + rand() * 1.05,
    swayFreq: 0.52 + rand() * 0.60,
    phase: rand() * Math.PI * 2,
    glyphSeed: (i + 1) * 37,
  }));

  const mapleLeaves: MapleLeaf[] = Array.from({ length: 6 }, () => ({
    x: 0.64 + rand() * 0.35,
    y: 0.06 + rand() * 0.72,
    size: 6.5 + rand() * 4.0,
    vx: -0.013 - rand() * 0.010,
    vy: 0.014 + rand() * 0.012,
    rot: rand() * Math.PI * 2,
    vRot: (rand() - 0.5) * 0.9,
    flipFreq: 0.85 + rand() * 1.2,
    phase: rand() * Math.PI * 2,
    warm: rand() > 0.74,
  }));

  const fireflies: ForestFirefly[] = Array.from({ length: 36 }, (_, i) => ({
    cx: i % 3 === 0 ? 0.52 + rand() * 0.45 : 0.30 + rand() * 0.68,
    cy: 0.12 + rand() * 0.78,
    ax: 0.025 + rand() * 0.065,
    ay: 0.020 + rand() * 0.055,
    fx: 0.16 + rand() * 0.28,
    fy: 0.14 + rand() * 0.26,
    px: rand() * Math.PI * 2,
    py: rand() * Math.PI * 2,
    r: 1.5 + Math.pow(rand(), 1.5) * 2.4,
    pulseFreq: 0.55 + rand() * 0.95,
    pulsePhase: rand() * Math.PI * 2,
    gold: i % 5 === 0,
    crimson: i % 13 === 0,
  }));

  // 名侦探柯南 · 怪盗基德（月下の奇術師）专属粒子池
  const kidCards: KidPlayingCard[] = Array.from({ length: 8 }, (_, i) => ({
    x: 0.56 + rand() * 0.41,
    y: 0.08 + rand() * 0.78,
    vx: -0.014 - rand() * 0.014,
    vy: 0.008 + (rand() - 0.35) * 0.016,
    w: 15 + rand() * 6,
    h: 22 + rand() * 8,
    rot: -0.6 + rand() * 1.2,
    vRot: (rand() - 0.5) * 0.85,
    flipFreq: 1.35 + rand() * 1.45,
    swayFreq: 0.62 + rand() * 0.55,
    phase: rand() * Math.PI * 2,
    suit: (i % 4) as 0 | 1 | 2 | 3,
  }));

  const kidFeathers: KidFeather[] = Array.from({ length: 12 }, () => ({
    x: 0.56 + rand() * 0.42,
    y: 0.06 + rand() * 0.82,
    len: 15 + rand() * 12,
    vx: -0.010 - rand() * 0.010,
    vy: 0.012 + rand() * 0.013,
    swayAmp: 0.012 + rand() * 0.014,
    swayFreq: 0.72 + rand() * 0.65,
    rot: -0.5 + rand() * 1.0,
    phase: rand() * Math.PI * 2,
  }));

  const kidSparkles: KidSparkle[] = Array.from({ length: 24 }, (_, i) => ({
    x: 0.52 + rand() * 0.46,
    y: 0.05 + rand() * 0.82,
    r: 1.4 + rand() * 2.2,
    pulseFreq: 0.8 + rand() * 1.4,
    phase: rand() * Math.PI * 2,
    tint: (i % 9 === 0 ? 2 : i % 3 === 0 ? 1 : 0) as 0 | 1 | 2,
  }));

  // 名侦探柯南 · 灰原哀（霁雪初晴）专属粒子池
  const haibaraFlakes: HaibaraSnowflake[] = Array.from({ length: 18 }, (_, i) => ({
    x: 0.54 + rand() * 0.45,
    y: 0.04 + rand() * 0.86,
    r: 4.2 + rand() * 5.2,
    vx: -0.008 - rand() * 0.009,
    vy: 0.013 + rand() * 0.013,
    swayAmp: 0.009 + rand() * 0.011,
    swayFreq: 0.55 + rand() * 0.55,
    rot: rand() * Math.PI * 2,
    vRot: (rand() - 0.5) * 0.48,
    phase: rand() * Math.PI * 2,
    tint: (i % 4 === 0 ? 1 : i % 3 === 0 ? 2 : 0) as 0 | 1 | 2,
  }));

  const haibaraMotes: HaibaraIceMote[] = Array.from({ length: 22 }, (_, i) => ({
    x: 0.52 + rand() * 0.46,
    y: 0.06 + rand() * 0.82,
    r: 1.5 + rand() * 2.4,
    vx: -0.005 - rand() * 0.006,
    vy: 0.005 + rand() * 0.008,
    pulseFreq: 0.65 + rand() * 1.1,
    phase: rand() * Math.PI * 2,
    prism: i % 3 === 0,
  }));

  const haibaraPetals: HaibaraPetal[] = Array.from({ length: 5 }, () => ({
    x: 0.72 + rand() * 0.27,
    y: 0.08 + rand() * 0.64,
    size: 4.4 + rand() * 3.2,
    vx: -0.013 - rand() * 0.010,
    vy: 0.011 + rand() * 0.011,
    swayAmp: 0.010 + rand() * 0.012,
    swayFreq: 0.62 + rand() * 0.55,
    rot: rand() * Math.PI * 2,
    vRot: (rand() - 0.5) * 0.75,
    flipFreq: 0.9 + rand() * 1.1,
    phase: rand() * Math.PI * 2,
  }));

  // 晴日老师水彩分层精灵按需懒加载（仅切入 nyanko-light 时解码，其他主题零开销）
  let nyankoSpritesLoaded = false;
  let nyankoBranchImg: HTMLImageElement | null = null;
  let nyankoChimeImg: HTMLImageElement | null = null;
  let nyankoTanzakuImg: HTMLImageElement | null = null;
  let nyankoSmoothWind = 0.42;
  let nyankoBellAngle = 0.05;
  let nyankoBellVel = 0;
  let nyankoTanzAngle = 0.08;
  let nyankoTanzVel = 0;
  let nyankoChimeCooldown = 0;
  const nyankoChimeRings: ChimeRing[] = [];

  const ensureNyankoSprites = () => {
    if (nyankoSpritesLoaded) return;
    nyankoSpritesLoaded = true;
    const load = (src: string) => {
      const im = new Image();
      im.decoding = "async";
      im.onload = () => {
        if (!disposed && activeMode() === "nyanko-light" && reducedMotionQuery?.matches) {
          renderFrame("nyanko-light", 0);
        }
      };
      im.src = src;
      return im;
    };
    nyankoBranchImg = load(nyankoBranchUrl);
    nyankoChimeImg = load(nyankoChimeUrl);
    nyankoTanzakuImg = load(nyankoTanzakuUrl);
  };

  // 柯南双主题 GPU WebGL 多层视差控制器 + 自然呼吸风场（静谧微风 ⇄ 柔和长风，与 2D 氛围粒子同风场驱动）
  let kidBackdropEl: HTMLElement | null = null;
  let haibaraBackdropEl: HTMLElement | null = null;
  let conanWind = 0.38;
  let conanWindV = 0;
  let conanKidPhase = 0;
  let conanHaiPhase = 0;
  let lastConanFxTime = 0;

  const kidMists = Array.from({ length: 5 }, (_, i) => ({
    x: 0.58 + i * 0.11,
    y: 0.70 + (i % 3) * 0.09,
    rx: 130 + (i % 3) * 55,
    ry: 38 + (i % 2) * 18,
    speed: 0.006 + i * 0.0022,
    alpha: 0.055 + (i % 2) * 0.025,
  }));

  const stepConanWind = (t: number, dt: number) => {
    if (dt <= 0) return;
    const calm = 0.26 + 0.09 * Math.sin(t * 0.44) + 0.05 * Math.sin(t * 0.81 + 1.4);
    const swell1 = Math.pow(Math.max(0, Math.sin(t * 0.29 + 0.35)), 3.0) * 0.62;
    const swell2 = Math.pow(Math.max(0, Math.sin(t * 0.19 + 2.30)), 4.0) * 0.48;
    // 长风中夹几次短促起伏，让发梢先感到风，布料的惯性由着色器按位置处理。
    const gust = Math.max(0, Math.sin(t * 1.17 + 0.65 * Math.sin(t * 0.37)));
    const targetWind = calm + swell1 + swell2 + gust * gust * (0.09 + 0.13 * swell1);
    const wSpring = 2.0;
    const zSpring = 0.78;
    const acc = -wSpring * wSpring * (conanWind - targetWind) - 2 * zSpring * wSpring * conanWindV;
    conanWindV += acc * dt;
    conanWind = Math.max(0.10, Math.min(1.65, conanWind + conanWindV * dt));
    conanKidPhase += dt * (1.85 + conanWind * 0.92);
    conanHaiPhase += dt * (1.62 + conanWind * 0.78);
  };

  let conanGl: ConanWebglController | null = null;
  if (conanGlCanvas) {
    conanGl = createConanWebglController(conanGlCanvas, (readyMode) => {
      if (!disposed && activeMode() === readyMode && reducedMotionQuery?.matches) {
        renderFrame(readyMode, 0);
      }
    });
  }

  const readBackdropOpacity = (cached: HTMLElement | null, selector: string, fallback: number): [number, HTMLElement | null] => {
    const el = cached && cached.isConnected ? cached : canvas.parentElement?.querySelector<HTMLElement>(selector) ?? null;
    if (!el) return [fallback, null];
    const parsed = Number.parseFloat(window.getComputedStyle(el).opacity);
    return [Number.isFinite(parsed) ? parsed : fallback, el];
  };

  let disposed = false;
  let rafId = 0;
  let resizeTimer: number | undefined;
  let width = 0;
  let height = 0;
  let simTime = 6.4;
  let lastPaintTs = 0;

  const ctx = canvas.getContext("2d");
  const reducedMotionQuery =
    typeof window !== "undefined" && typeof window.matchMedia === "function"
      ? window.matchMedia("(prefers-reduced-motion: reduce)")
      : null;

  const activeMode = (): AmbientBackdropMode | null => {
    const t = document.documentElement.dataset.theme;
    return t === "zhaolie-dark" ||
      t === "zhaolie-light" ||
      t === "gujian-light" ||
      t === "nanyuan-light" ||
      t === "nyanko-light" ||
      t === "nyanko-dark" ||
      t === "kid-dark" ||
      t === "haibara-light"
      ? t
      : null;
  };

  const syncSize = (conan: boolean) => {
    if (isWindowResizing() && width > 0 && height > 0) return true;
    const w = window.innerWidth;
    const h = window.innerHeight;
    if (!w || !h || !ctx) return false;
    // 光雾和粒子单独限制像素量，人物仍由 WebGL 按原有分辨率绘制。
    const dpr = Math.min(window.devicePixelRatio || 1, conan ? Math.min(1.25, 1600 / Math.max(w, h)) : 1.5);
    const pw = Math.max(1, Math.round(w * dpr));
    const ph = Math.max(1, Math.round(h * dpr));
    if (canvas.width !== pw || canvas.height !== ph) {
      canvas.width = pw;
      canvas.height = ph;
      lastConanFxTime = 0;
    }
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    width = w;
    height = h;
    return true;
  };

  const releaseCanvas = () => {
    if (canvas.width !== 1 || canvas.height !== 1) {
      canvas.width = 1;
      canvas.height = 1;
    }
    conanGl?.release();
  };

  const drawZhaolieDark = (t: number, dt: number) => {
    if (!ctx) return;
    ctx.clearRect(0, 0, width, height);

    const breathA = 0.9 + 0.12 * Math.sin(t * 0.52);
    const breathB = 0.88 + 0.12 * Math.cos(t * 0.41 + 1.1);

    const g1 = ctx.createRadialGradient(
      width * 0.72,
      height * 1.06,
      0,
      width * 0.72,
      height * 1.06,
      Math.max(width * 0.56, height * 0.74),
    );
    g1.addColorStop(0, `rgba(218, 76, 48, ${(0.22 * breathA).toFixed(4)})`);
    g1.addColorStop(0.28, `rgba(224, 134, 68, ${(0.105 * breathA).toFixed(4)})`);
    g1.addColorStop(0.58, `rgba(146, 52, 40, ${(0.036 * breathA).toFixed(4)})`);
    g1.addColorStop(1, "rgba(16, 16, 18, 0)");
    ctx.fillStyle = g1;
    ctx.fillRect(0, 0, width, height);

    const g2 = ctx.createRadialGradient(
      width * 0.28,
      height * 1.08,
      0,
      width * 0.28,
      height * 1.08,
      Math.max(width * 0.42, height * 0.56),
    );
    g2.addColorStop(0, `rgba(232, 178, 92, ${(0.115 * breathB).toFixed(4)})`);
    g2.addColorStop(0.45, `rgba(186, 84, 52, ${(0.042 * breathB).toFixed(4)})`);
    g2.addColorStop(1, "rgba(16, 16, 18, 0)");
    ctx.fillStyle = g2;
    ctx.fillRect(0, 0, width, height);

    const rim = ctx.createLinearGradient(0, height * 0.86, 0, height);
    rim.addColorStop(0, "rgba(223, 97, 70, 0)");
    rim.addColorStop(1, `rgba(223, 97, 70, ${(0.065 * breathA).toFixed(4)})`);
    ctx.fillStyle = rim;
    ctx.fillRect(0, height * 0.86, width, height * 0.14);

    ctx.save();
    ctx.globalCompositeOperation = "screen";

    for (let k = 0; k < 2; k++) {
      const cx = width * (0.72 + k * 0.14) + Math.sin(t * 0.32 + k * 2.1) * 28;
      const cy = height * (0.86 - k * 0.1);
      const rx = width * (0.14 + k * 0.04);
      const ry = height * (0.52 + k * 0.08);
      ctx.save();
      ctx.translate(cx, cy);
      ctx.rotate(-0.18 - k * 0.08 + Math.sin(t * 0.25 + k) * 0.03);
      ctx.scale(rx, ry);
      const rg = ctx.createRadialGradient(0, 0, 0, 0, 0, 1);
      rg.addColorStop(0, k === 0 ? "rgba(226, 104, 68, 0.072)" : "rgba(236, 186, 102, 0.052)");
      rg.addColorStop(0.45, k === 0 ? "rgba(226, 126, 76, 0.026)" : "rgba(232, 162, 88, 0.018)");
      rg.addColorStop(1, "rgba(0, 0, 0, 0)");
      ctx.fillStyle = rg;
      ctx.beginPath();
      ctx.arc(0, 0, 1, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
    }

    for (const p of embers) {
      if (dt > 0) {
        p.y -= p.vy * dt;
        p.x += (p.vx + Math.sin(t * p.swayFreq + p.phase) * p.swayAmp) * dt;
        if (p.y < 0.04 || p.x > 1.04) {
          p.y = 1.02 + rand() * 0.08;
          p.x = 0.04 + rand() * 0.92;
        }
      }
      const px = p.x * width;
      const py = p.y * height;

      const fadeBottom = Math.min(1, (1.03 - p.y) / 0.1);
      const fadeTop = Math.max(0, Math.min(1, (p.y - 0.1) / 0.34));
      const centerDist = Math.hypot((p.x - 0.54) * 1.4, (p.y - 0.48) * 1.8);
      const centerQuiet = Math.min(1, 0.35 + centerDist * 0.72);
      const flicker = 0.62 + 0.38 * Math.sin(t * p.flickerFreq + p.phase);
      const alpha = fadeBottom * fadeTop * centerQuiet * flicker * 0.88;
      if (alpha <= 0.02) continue;

      const rgb = p.warmth > 0.78 ? "255, 224, 162" : p.warmth > 0.35 ? "242, 168, 86" : "232, 96, 66";
      const haloR = p.r * 5.2;
      const hg = ctx.createRadialGradient(px, py, 0, px, py, haloR);
      hg.addColorStop(0, `rgba(${rgb}, ${(alpha * 0.45).toFixed(3)})`);
      hg.addColorStop(0.42, `rgba(${rgb}, ${(alpha * 0.13).toFixed(3)})`);
      hg.addColorStop(1, `rgba(${rgb}, 0)`);
      ctx.fillStyle = hg;
      ctx.beginPath();
      ctx.arc(px, py, haloR, 0, Math.PI * 2);
      ctx.fill();

      if (p.streak > 0) {
        const tg = ctx.createLinearGradient(px, py, px - p.streak * 0.35, py + p.streak);
        tg.addColorStop(0, `rgba(${rgb}, ${(alpha * 0.55).toFixed(3)})`);
        tg.addColorStop(1, `rgba(${rgb}, 0)`);
        ctx.strokeStyle = tg;
        ctx.lineWidth = Math.max(0.7, p.r * 0.65);
        ctx.beginPath();
        ctx.moveTo(px, py);
        ctx.lineTo(px - p.streak * 0.35, py + p.streak);
        ctx.stroke();
      }

      ctx.fillStyle = `rgba(255, 242, 220, ${(alpha * 0.92).toFixed(3)})`;
      ctx.beginPath();
      ctx.arc(px, py, p.r * 0.72, 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.restore();
  };

  const drawZhaolieLight = (t: number, dt: number) => {
    if (!ctx) return;
    ctx.clearRect(0, 0, width, height);

    const sunPulse = 0.9 + 0.1 * Math.sin(t * 0.48);
    const sun = ctx.createRadialGradient(
      width * 0.96,
      height * -0.02,
      0,
      width * 0.96,
      height * -0.02,
      Math.max(width * 0.62, height * 0.84),
    );
    sun.addColorStop(0, `rgba(244, 174, 72, ${(0.4 * sunPulse).toFixed(4)})`);
    sun.addColorStop(0.28, `rgba(236, 146, 74, ${(0.2 * sunPulse).toFixed(4)})`);
    sun.addColorStop(0.58, `rgba(220, 108, 72, ${(0.072 * sunPulse).toFixed(4)})`);
    sun.addColorStop(1, "rgba(243, 243, 238, 0)");
    ctx.fillStyle = sun;
    ctx.fillRect(0, 0, width, height);

    const coolAir = ctx.createRadialGradient(
      width * 0.12,
      height * 0.94,
      0,
      width * 0.12,
      height * 0.94,
      Math.max(width * 0.48, height * 0.62),
    );
    coolAir.addColorStop(0, "rgba(86, 156, 152, 0.105)");
    coolAir.addColorStop(0.52, "rgba(110, 168, 164, 0.038)");
    coolAir.addColorStop(1, "rgba(243, 243, 238, 0)");
    ctx.fillStyle = coolAir;
    ctx.fillRect(0, 0, width, height);

    const diag = Math.hypot(width, height);
    const minSide = Math.min(width, height);

    for (const b of BEAMS) {
      const sway = Math.sin(t * b.speed + b.phase) * 0.024;
      const breath = 0.74 + 0.26 * Math.sin(t * (b.speed * 1.4) + b.phase + 0.8);
      const ang = b.angle + sway;
      const ox = b.ox * width;
      const oy = b.oy * height;
      const len = b.length * diag * 0.58;
      const halfW = b.width * minSide * 0.44;
      const a = b.alpha * breath;
      const rgb =
        b.tint === "sun"
          ? "246, 188, 84"
          : b.tint === "gold"
            ? "234, 158, 64"
            : b.tint === "rose"
              ? "218, 108, 74"
              : "240, 174, 88";

      ctx.save();
      ctx.translate(ox, oy);
      ctx.rotate(ang);
      ctx.translate(len * 0.48, 0);
      ctx.scale(len * 0.58, halfW);
      const bg = ctx.createRadialGradient(-0.32, 0, 0, 0, 0, 1);
      bg.addColorStop(0, `rgba(${rgb}, ${(a * 1.35).toFixed(4)})`);
      bg.addColorStop(0.32, `rgba(${rgb}, ${(a * 0.78).toFixed(4)})`);
      bg.addColorStop(0.68, `rgba(${rgb}, ${(a * 0.24).toFixed(4)})`);
      bg.addColorStop(1, `rgba(${rgb}, 0)`);
      ctx.fillStyle = bg;
      ctx.beginPath();
      ctx.arc(0, 0, 1, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
    }

    for (const m of motes) {
      if (dt > 0) {
        m.x += m.vx * dt;
        m.y += (m.vy + Math.sin(t * 0.65 + m.phase) * 0.004) * dt;
        if (m.x < 0.22 || m.y > 0.96) {
          m.x = 0.56 + rand() * 0.44;
          m.y = 0.02 + rand() * 0.56;
        }
      }
      const px = m.x * width;
      const py = m.y * height;
      const pulse = 0.46 + 0.54 * Math.sin(t * m.pulseFreq + m.phase);
      const centerDist = Math.hypot((m.x - 0.52) * 1.5, (m.y - 0.54) * 1.9);
      const centerQuiet = Math.min(1, 0.3 + centerDist * 0.8);
      const sunNear = Math.max(0.25, 1.05 - Math.hypot((1 - m.x) * 1.05, m.y * 0.95));
      const alpha = Math.min(0.95, (0.36 + sunNear * 0.6) * pulse * centerQuiet);
      if (alpha <= 0.06) continue;

      const rgb = m.warm > 0.42 ? "224, 142, 34" : "206, 86, 56";
      const haloR = m.r * 4.4;
      const g = ctx.createRadialGradient(px, py, 0, px, py, haloR);
      g.addColorStop(0, `rgba(255, 250, 232, ${(alpha * 0.96).toFixed(3)})`);
      g.addColorStop(0.28, `rgba(${rgb}, ${(alpha * 0.62).toFixed(3)})`);
      g.addColorStop(0.65, `rgba(${rgb}, ${(alpha * 0.16).toFixed(3)})`);
      g.addColorStop(1, `rgba(${rgb}, 0)`);
      ctx.fillStyle = g;
      ctx.beginPath();
      ctx.arc(px, py, haloR, 0, Math.PI * 2);
      ctx.fill();

      ctx.fillStyle = `rgba(${rgb}, ${(alpha * 0.85).toFixed(3)})`;
      ctx.beginPath();
      ctx.arc(px, py, m.r * 0.68, 0, Math.PI * 2);
      ctx.fill();

      if (m.glint && pulse > 0.62) {
        const arm = m.r * 4.2 * pulse;
        ctx.save();
        ctx.strokeStyle = `rgba(${rgb}, ${(alpha * 0.55).toFixed(3)})`;
        ctx.lineWidth = 0.85;
        ctx.beginPath();
        ctx.moveTo(px - arm, py);
        ctx.lineTo(px + arm, py);
        ctx.moveTo(px, py - arm);
        ctx.lineTo(px, py + arm);
        ctx.stroke();
        ctx.restore();
      }
    }
  };

  // 故剑 · 缣帛素诏特效：右侧袅娜篆烟轻岚 + 3D 翻转微闪的汉简鎏金箔微粒
  const drawGujianLight = (t: number, dt: number) => {
    if (!ctx) return;
    ctx.clearRect(0, 0, width, height);

    // 1. 右侧极柔和的古绢暖金微光 + 两缕缓慢上升摇曳的羽化篆烟
    const warmBreath = 0.88 + 0.12 * Math.sin(t * 0.42);
    const glow = ctx.createRadialGradient(
      width * 0.88,
      height * 0.62,
      0,
      width * 0.88,
      height * 0.62,
      Math.max(width * 0.34, height * 0.56),
    );
    glow.addColorStop(0, `rgba(210, 162, 82, ${(0.12 * warmBreath).toFixed(4)})`);
    glow.addColorStop(0.55, `rgba(186, 134, 62, ${(0.045 * warmBreath).toFixed(4)})`);
    glow.addColorStop(1, "rgba(245, 239, 227, 0)");
    ctx.fillStyle = glow;
    ctx.fillRect(0, 0, width, height);

    for (let k = 0; k < 2; k++) {
      const baseX = width * (0.76 + k * 0.12);
      for (let s = 0; s < 5; s++) {
        const frac = s / 4;
        const py = height * (0.92 - frac * 0.54) - ((t * 14 + s * 42 + k * 70) % 70);
        const px = baseX + Math.sin(t * 0.52 + frac * 3.4 + k * 1.9) * (22 + frac * 18);
        const rad = (54 + frac * 46) * (0.9 + 0.1 * Math.sin(t * 0.6 + s));
        const a = (1 - frac * 0.65) * (k === 0 ? 0.055 : 0.042);
        const sg = ctx.createRadialGradient(px, py, 0, px, py, rad);
        sg.addColorStop(0, `rgba(196, 152, 88, ${a.toFixed(4)})`);
        sg.addColorStop(0.55, `rgba(182, 146, 98, ${(a * 0.36).toFixed(4)})`);
        sg.addColorStop(1, "rgba(245, 239, 227, 0)");
        ctx.fillStyle = sg;
        ctx.beginPath();
        ctx.arc(px, py, rad, 0, Math.PI * 2);
        ctx.fill();
      }
    }

    // 2. 翻转微闪的汉简鎏金箔微粒（仅右侧飘动，绝不打扰左侧侧栏与正中阅读）
    for (const f of goldFlakes) {
      if (dt > 0) {
        f.y += f.vy * dt;
        f.x += (f.vx + Math.sin(t * 0.55 + f.phase) * 0.005) * dt;
        f.rot += f.vRot * dt;
        if (f.y < 0.04 || f.x < 0.48 || f.x > 0.99) {
          f.y = 0.96 + rand() * 0.05;
          f.x = 0.60 + rand() * 0.36;
        }
      }
      const px = f.x * width;
      const py = f.y * height;
      const fadeV = Math.min(1, (1 - f.y) / 0.12) * Math.min(1, Math.max(0, (f.y - 0.06) / 0.18));
      const fadeL = Math.min(1, Math.max(0, (f.x - 0.50) / 0.16));
      const tumble = Math.cos(t * f.tumbleFreq + f.phase);
      const glint = Math.pow(Math.abs(tumble), 0.7);
      const alpha = fadeV * fadeL * (0.28 + 0.58 * glint);
      if (alpha <= 0.04) continue;

      ctx.save();
      ctx.translate(px, py);
      ctx.rotate(f.rot);
      ctx.scale(1, Math.max(0.18, Math.abs(tumble)));
      ctx.fillStyle = f.cinnabar
        ? `rgba(186, 66, 52, ${(alpha * 0.72).toFixed(3)})`
        : `rgba(186, 132, 46, ${(alpha * 0.78).toFixed(3)})`;
      ctx.beginPath();
      ctx.moveTo(0, -f.h);
      ctx.lineTo(f.w, 0);
      ctx.lineTo(0, f.h);
      ctx.lineTo(-f.w * 0.85, 0);
      ctx.closePath();
      ctx.fill();

      // 金箔翻至迎光面时闪出一丝柔金高光
      if (!f.cinnabar && glint > 0.86) {
        ctx.fillStyle = `rgba(255, 244, 210, ${(alpha * 0.85).toFixed(3)})`;
        ctx.beginPath();
        ctx.arc(0, 0, Math.min(f.w, f.h) * 0.48, 0, Math.PI * 2);
        ctx.fill();
      }
      ctx.restore();
    }
  };

  // 南园 · 烟雨少陵特效：极细腻斜织青岚烟雨丝 + 自右上花枝漫落的海棠绯花瓣
  const drawNanyuanLight = (t: number, dt: number) => {
    if (!ctx) return;
    ctx.clearRect(0, 0, width, height);

    // 1. 右上月华与右下烟岚轻晕
    const mistPulse = 0.90 + 0.10 * Math.sin(t * 0.38);
    const moonHalo = ctx.createRadialGradient(
      width * 0.73,
      height * 0.19,
      0,
      width * 0.73,
      height * 0.19,
      Math.max(width * 0.24, height * 0.34),
    );
    moonHalo.addColorStop(0, `rgba(220, 232, 232, ${(0.22 * mistPulse).toFixed(4)})`);
    moonHalo.addColorStop(0.55, `rgba(130, 174, 172, ${(0.055 * mistPulse).toFixed(4)})`);
    moonHalo.addColorStop(1, "rgba(247, 248, 243, 0)");
    ctx.fillStyle = moonHalo;
    ctx.fillRect(0, 0, width, height);

    // 2. 极细腻斜织烟雨丝（仅右侧烟雨区域，左与中庭保持绝对纯净）
    ctx.save();
    ctx.lineCap = "round";
    for (const d of drizzles) {
      if (dt > 0) {
        d.y += d.speed * dt;
        d.x -= d.speed * 0.26 * dt;
        if (d.y > 1.06 || d.x < 0.52) {
          d.y = -0.06 - rand() * 0.12;
          d.x = 0.62 + rand() * 0.44;
        }
      }
      const px = d.x * width;
      const py = d.y * height;
      const dx = -d.len * 0.28;
      const dy = d.len;
      const fadeL = Math.min(1, Math.max(0, (d.x - 0.54) / 0.18));
      const fadeV = Math.min(1, Math.max(0, (1.02 - d.y) / 0.18));
      const a = d.alpha * fadeL * fadeV;
      if (a <= 0.015) continue;

      const rg = ctx.createLinearGradient(px, py, px + dx, py + dy);
      rg.addColorStop(0, "rgba(92, 140, 138, 0)");
      rg.addColorStop(0.55, `rgba(92, 140, 138, ${a.toFixed(3)})`);
      rg.addColorStop(1, "rgba(92, 140, 138, 0)");
      ctx.strokeStyle = rg;
      ctx.lineWidth = 0.9;
      ctx.beginPath();
      ctx.moveTo(px, py);
      ctx.lineTo(px + dx, py + dy);
      ctx.stroke();
    }
    ctx.restore();

    // 3. 右下烟岚间极微弱的水雾涟漪（2 环缓慢舒展消散）
    for (let r = 0; r < 2; r++) {
      const cyc = ((t * 0.16 + r * 0.52) % 1);
      const rx = width * (0.76 + r * 0.13);
      const ry = height * (0.88 - r * 0.05);
      const rad = 10 + cyc * 46;
      const ra = Math.sin(cyc * Math.PI) * 0.11;
      if (ra > 0.01) {
        ctx.save();
        ctx.strokeStyle = `rgba(74, 134, 128, ${ra.toFixed(3)})`;
        ctx.lineWidth = 0.9;
        ctx.beginPath();
        ctx.ellipse(rx, ry, rad, rad * 0.34, 0, 0, Math.PI * 2);
        ctx.stroke();
        ctx.restore();
      }
    }

    // 4. 自右上花枝微风慢落的半透明海棠绯花瓣（宋画水彩轻瓣）
    for (const p of petals) {
      if (dt > 0) {
        p.x += (p.vx + Math.sin(t * p.swayFreq + p.phase) * p.swayAmp) * dt;
        p.y += p.vy * dt;
        p.rot += p.vRot * dt;
        if (p.y > 0.98 || p.x < 0.48) {
          p.x = 0.72 + rand() * 0.28;
          p.y = 0.12 + rand() * 0.28;
        }
      }
      const px = p.x * width;
      const py = p.y * height;
      const fadeL = Math.min(1, Math.max(0, (p.x - 0.50) / 0.16));
      const fadeBottom = Math.min(1, Math.max(0, (0.98 - p.y) / 0.16));
      const fadeTop = Math.min(1, Math.max(0, (p.y - 0.08) / 0.10));
      const alpha = fadeL * fadeBottom * fadeTop * 0.62;
      if (alpha <= 0.03) continue;

      const flip = 0.48 + 0.52 * Math.abs(Math.cos(t * p.flipFreq + p.phase));
      ctx.save();
      ctx.translate(px, py);
      ctx.rotate(p.rot);
      ctx.scale(1, flip);

      const pg = ctx.createRadialGradient(-p.size * 0.2, -p.size * 0.1, 0, 0, 0, p.size * 1.15);
      if (p.tint > 0.45) {
        pg.addColorStop(0, `rgba(216, 114, 130, ${(alpha * 0.92).toFixed(3)})`);
        pg.addColorStop(0.65, `rgba(238, 174, 184, ${(alpha * 0.76).toFixed(3)})`);
        pg.addColorStop(1, `rgba(252, 232, 236, ${(alpha * 0.30).toFixed(3)})`);
      } else {
        pg.addColorStop(0, `rgba(194, 92, 108, ${(alpha * 0.85).toFixed(3)})`);
        pg.addColorStop(0.65, `rgba(232, 162, 174, ${(alpha * 0.70).toFixed(3)})`);
        pg.addColorStop(1, `rgba(250, 228, 232, ${(alpha * 0.28).toFixed(3)})`);
      }
      ctx.fillStyle = pg;
      ctx.beginPath();
      ctx.moveTo(0, -p.size * 0.9);
      ctx.bezierCurveTo(p.size * 0.85, -p.size * 0.55, p.size * 0.75, p.size * 0.65, 0, p.size * 0.92);
      ctx.bezierCurveTo(-p.size * 0.75, p.size * 0.65, -p.size * 0.85, -p.size * 0.55, 0, -p.size * 0.9);
      ctx.closePath();
      ctx.fill();
      ctx.restore();
    }
  };

  // 《友人帐》3D 舒卷归名和纸名签（浅色淡金暖光 / 深色月白翠青灵辉）
  const drawNameSlip = (s: NameSlip, t: number, isDark: boolean, alphaScale: number) => {
    if (!ctx) return;
    const px = s.x * width;
    const py = s.y * height;
    const fadeL = Math.min(1, Math.max(0, (s.x - 0.52) / 0.14));
    const fadeT = Math.min(1, Math.max(0, (s.y - 0.05) / 0.16));
    const fadeB = Math.min(1, Math.max(0, (0.93 - s.y) / 0.14));
    const curl = Math.cos(t * s.curlFreq + s.phase);
    const scaleX = 0.36 + 0.64 * Math.abs(curl);
    const bend = Math.sin(t * s.curlFreq * 0.8 + s.phase) * 4.2;
    const baseA = fadeL * fadeT * fadeB * alphaScale;
    if (baseA <= 0.025) return;

    ctx.save();
    ctx.translate(px, py);
    ctx.rotate(s.rot + Math.sin(t * s.swayFreq + s.phase) * 0.18);
    ctx.scale(scaleX, 1);

    const haloR = s.h * 0.92;
    const hg = ctx.createRadialGradient(0, 0, 0, 0, 0, haloR);
    if (isDark) {
      hg.addColorStop(0, `rgba(116, 232, 188, ${(baseA * 0.42).toFixed(3)})`);
      hg.addColorStop(0.5, `rgba(220, 248, 236, ${(baseA * 0.14).toFixed(3)})`);
      hg.addColorStop(1, "rgba(11, 20, 19, 0)");
    } else {
      hg.addColorStop(0, `rgba(238, 178, 86, ${(baseA * 0.30).toFixed(3)})`);
      hg.addColorStop(0.55, `rgba(122, 186, 128, ${(baseA * 0.12).toFixed(3)})`);
      hg.addColorStop(1, "rgba(250, 246, 235, 0)");
    }
    ctx.fillStyle = hg;
    ctx.beginPath();
    ctx.arc(0, 0, haloR, 0, Math.PI * 2);
    ctx.fill();

    const hw = s.w * 0.5;
    const hh = s.h * 0.5;
    const pg = ctx.createLinearGradient(-hw, -hh, hw, hh);
    if (isDark) {
      pg.addColorStop(0, `rgba(234, 248, 242, ${(baseA * 0.72).toFixed(3)})`);
      pg.addColorStop(0.55, `rgba(196, 236, 222, ${(baseA * 0.56).toFixed(3)})`);
      pg.addColorStop(1, `rgba(132, 212, 184, ${(baseA * 0.42).toFixed(3)})`);
    } else {
      pg.addColorStop(0, `rgba(255, 250, 236, ${(baseA * 0.86).toFixed(3)})`);
      pg.addColorStop(0.6, `rgba(246, 232, 204, ${(baseA * 0.76).toFixed(3)})`);
      pg.addColorStop(1, `rgba(235, 212, 172, ${(baseA * 0.60).toFixed(3)})`);
    }
    ctx.fillStyle = pg;
    ctx.beginPath();
    ctx.moveTo(-hw, -hh);
    ctx.quadraticCurveTo(bend * 0.4, -hh + 1.5, hw, -hh);
    ctx.quadraticCurveTo(hw + bend, 0, hw, hh);
    ctx.quadraticCurveTo(bend * 0.4, hh - 1.5, -hw, hh);
    ctx.quadraticCurveTo(-hw + bend, 0, -hw, -hh);
    ctx.closePath();
    ctx.fill();

    ctx.strokeStyle = isDark
      ? `rgba(200, 252, 234, ${(baseA * 0.52).toFixed(3)})`
      : `rgba(212, 152, 82, ${(baseA * 0.40).toFixed(3)})`;
    ctx.lineWidth = 0.75;
    ctx.stroke();

    ctx.strokeStyle = isDark
      ? `rgba(42, 118, 96, ${(baseA * 0.62).toFixed(3)})`
      : `rgba(104, 72, 42, ${(baseA * 0.44).toFixed(3)})`;
    ctx.lineWidth = 0.95;
    ctx.lineCap = "round";
    for (let g = 0; g < 3; g++) {
      const gy = -hh * 0.52 + g * (s.h * 0.25);
      const ox = bend * (0.28 + g * 0.14);
      const jitter = Math.sin(s.glyphSeed + g * 2.1) * (hw * 0.36);
      ctx.beginPath();
      ctx.moveTo(ox - hw * 0.34, gy - 2);
      ctx.quadraticCurveTo(ox + jitter, gy + 2, ox + hw * 0.32, gy + 3.5);
      ctx.stroke();
    }
    ctx.fillStyle = isDark
      ? `rgba(224, 88, 76, ${(baseA * 0.76).toFixed(3)})`
      : `rgba(207, 74, 61, ${(baseA * 0.60).toFixed(3)})`;
    ctx.beginPath();
    ctx.arc(bend * 0.18, -hh + 5.2, 1.3, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  };

  // 友人帐 · 晴日老师：纯自然柔缓夏风三级风铃物理 + 悬臂青枫树枝 + 28 片 S 波短册 + 归名纸页
  const drawNyankoLight = (t: number, dt: number) => {
    if (!ctx) return;
    ensureNyankoSprites();
    ctx.clearRect(0, 0, width, height);

    const isSession = Boolean(canvas.parentElement?.classList.contains("app-in-session"));
    const isNarrow = width <= 1120;

    // 舒缓丰润的自然初夏微风（幅度适中明显、零高频抽搐、完全不跟鼠标抖动）
    const rawWind =
      0.34 +
      0.34 * Math.sin(t * 0.50) +
      0.15 * Math.sin(t * 0.90 + 1.1) +
      Math.pow(Math.max(0, Math.sin(t * 0.30 + 0.4)), 3) * 0.85;
    if (dt > 0) {
      nyankoSmoothWind += (rawWind - nyankoSmoothWind) * Math.min(1, dt * 2.0);
    }
    const wind = nyankoSmoothWind;

    // 1. 右上暖阳绿荫氛围光与初夏叶隙光斑
    const sunPulse = 0.90 + 0.10 * Math.sin(t * 0.42);
    const sun = ctx.createRadialGradient(
      width * 0.92,
      height * 0.06,
      0,
      width * 0.92,
      height * 0.06,
      Math.max(width * 0.42, height * 0.60),
    );
    sun.addColorStop(0, `rgba(246, 186, 98, ${(0.20 * sunPulse).toFixed(4)})`);
    sun.addColorStop(0.45, `rgba(148, 202, 134, ${(0.09 * sunPulse).toFixed(4)})`);
    sun.addColorStop(1, "rgba(250, 246, 235, 0)");
    ctx.fillStyle = sun;
    ctx.fillRect(0, 0, width, height);

    for (const b of bokehs) {
      const px = (b.x + Math.sin(t * b.freq + b.phase) * b.swayAmp - wind * 0.006) * width;
      const py = (b.y + Math.cos(t * b.freq * 0.8 + b.phase) * b.swayAmp * 0.7) * height;
      const pulse = 0.55 + 0.45 * Math.sin(t * b.freq * 1.15 + b.phase);
      const a = pulse * (b.tint === 2 ? 0.15 : 0.11);
      const rgb = b.tint === 0 ? "116, 178, 114" : b.tint === 1 ? "234, 152, 72" : "255, 246, 224";
      const bg = ctx.createRadialGradient(px, py, b.r * 0.15, px, py, b.r);
      bg.addColorStop(0, `rgba(${rgb}, ${(a * 0.75).toFixed(4)})`);
      bg.addColorStop(0.75, `rgba(${rgb}, ${(a * 0.36).toFixed(4)})`);
      bg.addColorStop(1, `rgba(${rgb}, 0)`);
      ctx.fillStyle = bg;
      ctx.beginPath();
      ctx.arc(px, py, b.r, 0, Math.PI * 2);
      ctx.fill();
    }

    // 2. 与 CSS `right bottom / contain` 保持 1:1 比例同步：宽屏/高屏/窄屏/短屏下树枝、风铃与猫咪老师永不裁切重叠
    const IMG_W = 1344;
    const IMG_H = 756;
    const scale = Math.max(0.62, Math.min(1.30, Math.min(width / IMG_W, height / IMG_H)));
    const brW = 574;
    const brH = 332;
    const brOriginX = width - brW * scale;
    const brOriginY = 0;

    const branchDisp = (u: number) => {
      const flex = Math.pow(Math.max(0, 1 - u), 1.6);
      const dy = flex * (wind * 14.5 + Math.sin(t * 0.98 - u * 1.8) * 4.4) * scale;
      const dx = flex * (-wind * 6.8 + Math.cos(t * 0.82 - u * 1.4) * 2.2) * scale;
      return { dx, dy };
    };

    const knotLocalX = 371;
    const knotLocalY = 38;
    const knotDisp = branchDisp(knotLocalX / brW);
    const knotX = brOriginX + knotLocalX * scale + knotDisp.dx;
    const knotY = brOriginY + knotLocalY * scale + knotDisp.dy;

    if (dt > 0) {
      const targetBell = Math.min(0.32, Math.max(-0.22, wind * 0.145 + Math.sin(t * 0.78) * 0.036));
      const wBell = 1.85;
      const zBell = 0.42;
      const bellAcc = -wBell * wBell * (nyankoBellAngle - targetBell) - 2 * zBell * wBell * nyankoBellVel;
      nyankoBellVel += bellAcc * dt;
      nyankoBellAngle = Math.max(-0.26, Math.min(0.34, nyankoBellAngle + nyankoBellVel * dt));

      const targetTanz = Math.min(
        0.48,
        Math.max(-0.34, nyankoBellAngle * 1.38 + wind * 0.165 - nyankoBellVel * 0.11),
      );
      const wTz = 2.50;
      const zTz = 0.44;
      const tzAcc = -wTz * wTz * (nyankoTanzAngle - targetTanz) - 2 * zTz * wTz * nyankoTanzVel;
      nyankoTanzVel += tzAcc * dt;
      nyankoTanzAngle = Math.max(-0.36, Math.min(0.52, nyankoTanzAngle + nyankoTanzVel * dt));

      nyankoChimeCooldown = Math.max(0, nyankoChimeCooldown - dt);
      if (Math.abs(nyankoBellVel) > 0.11 && nyankoChimeCooldown <= 0) {
        const globeX = knotX - Math.sin(nyankoBellAngle) * 100 * scale;
        const globeY = knotY + Math.cos(nyankoBellAngle) * 100 * scale;
        nyankoChimeRings.push({
          x: globeX,
          y: globeY,
          r: 22 * scale,
          maxR: (78 + wind * 22) * scale,
          alpha: 0.30,
        });
        nyankoChimeCooldown = 2.5;
      }
      for (let i = nyankoChimeRings.length - 1; i >= 0; i--) {
        const rg = nyankoChimeRings[i];
        rg.r += 42 * scale * dt;
        rg.alpha -= 0.18 * dt;
        if (rg.alpha <= 0.01 || rg.r > rg.maxR) nyankoChimeRings.splice(i, 1);
      }
    }

    const spAlpha = isSession ? 0.36 : isNarrow ? 0.56 : 0.84;

    // 3. 一级：18 段悬臂弹性青枫树枝（右端紧贴视口右缘，左端枝梢柔韧摆动）
    if (nyankoBranchImg && nyankoBranchImg.complete && nyankoBranchImg.naturalWidth > 0) {
      ctx.save();
      ctx.globalAlpha = spAlpha;
      const strips = 18;
      const sw = brW / strips;
      for (let i = 0; i < strips; i++) {
        const sx = i * sw;
        const u = (sx + sw * 0.5) / brW;
        const d = branchDisp(u);
        ctx.drawImage(
          nyankoBranchImg,
          sx,
          0,
          Math.min(sw + 1.2, brW - sx),
          brH,
          brOriginX + sx * scale + d.dx,
          brOriginY + d.dy,
          (sw + 1.2) * scale,
          brH * scale,
        );
      }
      ctx.restore();
    }

    // 4. 玻璃风铃清辉涟漪
    for (const rg of nyankoChimeRings) {
      ctx.save();
      ctx.strokeStyle = `rgba(118, 184, 152, ${(rg.alpha * spAlpha).toFixed(3)})`;
      ctx.lineWidth = 1.15;
      ctx.beginPath();
      ctx.arc(rg.x, rg.y, rg.r, 0, Math.PI * 2);
      ctx.stroke();
      ctx.restore();
    }

    // 5. 三级：28 片细切 S 波翻卷和纸短册
    const clapperOffX = -21 * scale;
    const clapperOffY = 171 * scale;
    const cosB = Math.cos(nyankoBellAngle);
    const sinB = Math.sin(nyankoBellAngle);
    const tanzKnotX = knotX + clapperOffX * cosB - clapperOffY * sinB;
    const tanzKnotY = knotY + clapperOffX * sinB + clapperOffY * cosB;

    if (nyankoTanzakuImg && nyankoTanzakuImg.complete && nyankoTanzakuImg.naturalWidth > 0) {
      ctx.save();
      ctx.globalAlpha = spAlpha;
      ctx.translate(tanzKnotX, tanzKnotY);
      ctx.rotate(nyankoTanzAngle);
      const tzW = 104;
      const tzH = 124;
      const pivotX = 76;
      const pivotY = 12;
      const slices = 28;
      const sh = tzH / slices;
      for (let i = 0; i < slices; i++) {
        const sy = i * sh;
        const v = Math.max(0, (sy - pivotY) / (tzH - pivotY));
        const waveX =
          Math.pow(v, 1.45) *
          (Math.sin(t * 2.0 - v * 2.4) * (3.6 + Math.max(0, wind) * 4.4) - wind * 4.2);
        ctx.drawImage(
          nyankoTanzakuImg,
          0,
          sy,
          tzW,
          Math.min(sh + 0.8, tzH - sy),
          (-pivotX + waveX) * scale,
          (sy - pivotY) * scale,
          tzW * scale,
          (sh + 0.8) * scale,
        );
      }
      ctx.restore();
    }

    // 6. 二级：阻尼单摆玻璃风铃本体
    if (nyankoChimeImg && nyankoChimeImg.complete && nyankoChimeImg.naturalWidth > 0) {
      ctx.save();
      ctx.globalAlpha = spAlpha;
      ctx.translate(knotX, knotY);
      ctx.rotate(nyankoBellAngle);
      ctx.drawImage(nyankoChimeImg, -57 * scale, -10 * scale, 104 * scale, 185 * scale);
      ctx.restore();
    }

    // 7. 《友人帐》归名和纸页（避让猫咪老师脸部）
    for (const s of nameSlips) {
      if (dt > 0) {
        s.y += s.vy * dt;
        s.x += (s.vx - wind * 0.006 + Math.sin(t * s.swayFreq + s.phase) * 0.006) * dt;
        s.rot += s.vRot * dt;
        if (s.y < 0.04 || s.x < 0.52 || s.x > 0.99) {
          s.y = 0.44 + rand() * 0.16;
          s.x = 0.62 + rand() * 0.34;
        }
      }
      const faceDist = Math.hypot((s.x - 0.72) * 1.45, (s.y - 0.58) * 1.75);
      const faceClear = Math.min(1, Math.max(0, (faceDist - 0.14) / 0.12));
      drawNameSlip(s, t, false, (isSession ? 0.48 : 0.76) * faceClear);
    }

    // 8. 飘落初夏青枫嫩叶
    for (const l of mapleLeaves) {
      if (dt > 0) {
        l.x += (l.vx - wind * 0.010 + Math.sin(t * 0.7 + l.phase) * 0.008) * dt;
        l.y += l.vy * dt;
        l.rot += (l.vRot - wind * 0.3) * dt;
        if (l.y > 0.90 || l.x < 0.54) {
          l.x = 0.72 + rand() * 0.27;
          l.y = 0.04 + rand() * 0.20;
        }
      }
      const px = l.x * width;
      const py = l.y * height;
      const fadeL = Math.min(1, Math.max(0, (l.x - 0.55) / 0.14));
      const fadeB = Math.min(1, Math.max(0, (0.90 - l.y) / 0.16));
      const a = fadeL * fadeB * (isSession ? 0.36 : 0.54);
      if (a <= 0.03) continue;
      const flip = 0.45 + 0.55 * Math.abs(Math.cos(t * l.flipFreq + l.phase));
      ctx.save();
      ctx.translate(px, py);
      ctx.rotate(l.rot);
      ctx.scale(1, flip);
      ctx.fillStyle = l.warm ? `rgba(222, 148, 68, ${a.toFixed(3)})` : `rgba(98, 162, 102, ${a.toFixed(3)})`;
      ctx.beginPath();
      ctx.moveTo(0, -l.size);
      ctx.quadraticCurveTo(l.size * 0.72, -l.size * 0.18, 0, l.size);
      ctx.quadraticCurveTo(-l.size * 0.72, -l.size * 0.18, 0, -l.size);
      ctx.closePath();
      ctx.fill();
      ctx.restore();
    }
  };

  // 友人帐 · 妖狐大斑：石灯笼暖烛呼吸微光 + 金眸微辉 + 李萨如漫游森萤 + 银青妖力流光绸带 + 幽夜归名纸页
  const drawNyankoDark = (t: number, dt: number) => {
    if (!ctx) return;
    ctx.clearRect(0, 0, width, height);

    const IMG_W = 1344;
    const IMG_H = 756;
    // 与 CSS `right bottom / contain` 严格对齐，无论 16:9 / 21:9 / 4:3 石灯笼烛火与斑的双眸微光始终精准锚定
    const scale = Math.min(width / IMG_W, height / IMG_H);
    const ox = width - IMG_W * scale;
    const oy = height - IMG_H * scale;
    const isSession = Boolean(canvas.parentElement?.classList.contains("app-in-session"));

    const moonPulse = 0.88 + 0.12 * Math.sin(t * 0.36);
    const g1 = ctx.createRadialGradient(
      width * 0.80,
      height * 0.42,
      0,
      width * 0.80,
      height * 0.42,
      Math.max(width * 0.44, height * 0.64),
    );
    g1.addColorStop(0, `rgba(92, 214, 166, ${(0.14 * moonPulse).toFixed(4)})`);
    g1.addColorStop(0.42, `rgba(54, 142, 118, ${(0.052 * moonPulse).toFixed(4)})`);
    g1.addColorStop(1, "rgba(11, 20, 19, 0)");
    ctx.fillStyle = g1;
    ctx.fillRect(0, 0, width, height);

    ctx.save();
    ctx.globalCompositeOperation = "screen";

    if (!isSession) {
      const lx = ox + 1096 * scale;
      const ly = oy + 236 * scale;
      const flicker = 0.82 + 0.12 * Math.sin(t * 3.1) + 0.06 * Math.sin(t * 7.4 + 1.3);
      const lg = ctx.createRadialGradient(lx, ly, 0, lx, ly, 86 * scale);
      lg.addColorStop(0, `rgba(255, 218, 138, ${(0.34 * flicker).toFixed(3)})`);
      lg.addColorStop(0.32, `rgba(244, 174, 82, ${(0.14 * flicker).toFixed(3)})`);
      lg.addColorStop(1, "rgba(11, 20, 19, 0)");
      ctx.fillStyle = lg;
      ctx.beginPath();
      ctx.arc(lx, ly, 86 * scale, 0, Math.PI * 2);
      ctx.fill();

      const eyeBreath = 0.55 + 0.45 * Math.sin(t * 0.85);
      for (const [ex0, ey0] of [
        [864, 224],
        [914, 224],
      ]) {
        const ex = ox + ex0 * scale;
        const ey = oy + ey0 * scale;
        const eg = ctx.createRadialGradient(ex, ey, 0, ex, ey, 22 * scale);
        eg.addColorStop(0, `rgba(255, 216, 108, ${(0.24 * eyeBreath).toFixed(3)})`);
        eg.addColorStop(0.55, `rgba(232, 162, 62, ${(0.08 * eyeBreath).toFixed(3)})`);
        eg.addColorStop(1, "rgba(11, 20, 19, 0)");
        ctx.fillStyle = eg;
        ctx.beginPath();
        ctx.arc(ex, ey, 22 * scale, 0, Math.PI * 2);
        ctx.fill();
      }
    }

    for (let r = 0; r < 2; r++) {
      const pts = 26;
      ctx.beginPath();
      for (let i = 0; i <= pts; i++) {
        const u = i / pts;
        const rx = width * (0.56 + u * 0.44);
        const ry =
          height * (0.76 - u * 0.54 + r * 0.10) +
          Math.sin(u * 5.2 - t * (0.85 + r * 0.25) + r * 2.1) * (24 + u * 18) +
          Math.cos(u * 2.8 + t * 0.45) * 10;
        if (i === 0) ctx.moveTo(rx, ry);
        else ctx.lineTo(rx, ry);
      }
      const lg = ctx.createLinearGradient(width * 0.56, height * 0.78, width, height * 0.20);
      if (r === 0) {
        lg.addColorStop(0, "rgba(92, 214, 166, 0)");
        lg.addColorStop(0.35, "rgba(126, 232, 196, 0.13)");
        lg.addColorStop(0.72, "rgba(226, 248, 240, 0.17)");
        lg.addColorStop(1, "rgba(92, 214, 166, 0)");
      } else {
        lg.addColorStop(0, "rgba(224, 88, 76, 0)");
        lg.addColorStop(0.40, "rgba(92, 214, 166, 0.08)");
        lg.addColorStop(0.76, "rgba(224, 108, 92, 0.09)");
        lg.addColorStop(1, "rgba(92, 214, 166, 0)");
      }
      ctx.strokeStyle = lg;
      ctx.lineWidth = r === 0 ? 18 : 10;
      ctx.lineCap = "round";
      ctx.stroke();
      ctx.strokeStyle = r === 0 ? "rgba(232, 255, 246, 0.17)" : "rgba(148, 240, 206, 0.11)";
      ctx.lineWidth = 1.3;
      ctx.stroke();
    }

    for (const f of fireflies) {
      const nx = f.cx + Math.sin(t * f.fx + f.px) * f.ax;
      const ny = f.cy + Math.cos(t * f.fy + f.py) * f.ay;
      const px = nx * width;
      const py = ny * height;
      const centerDist = Math.hypot((nx - 0.50) * 1.4, (ny - 0.50) * 1.8);
      const centerQuiet = Math.min(1, 0.28 + centerDist * 0.78);
      const breath = Math.pow(0.5 + 0.5 * Math.sin(t * f.pulseFreq + f.pulsePhase), 2.2);
      const alpha = (0.08 + 0.86 * breath) * centerQuiet;
      if (alpha <= 0.04) continue;
      const rgb = f.crimson ? "232, 102, 88" : f.gold ? "244, 206, 118" : "96, 224, 174";
      const haloR = f.r * (4.6 + 2.4 * breath);
      const hg = ctx.createRadialGradient(px, py, 0, px, py, haloR);
      hg.addColorStop(0, `rgba(${rgb}, ${(alpha * 0.56).toFixed(3)})`);
      hg.addColorStop(0.38, `rgba(${rgb}, ${(alpha * 0.16).toFixed(3)})`);
      hg.addColorStop(1, `rgba(${rgb}, 0)`);
      ctx.fillStyle = hg;
      ctx.beginPath();
      ctx.arc(px, py, haloR, 0, Math.PI * 2);
      ctx.fill();
      ctx.fillStyle = `rgba(244, 255, 250, ${(alpha * 0.95).toFixed(3)})`;
      ctx.beginPath();
      ctx.arc(px, py, f.r * 0.65, 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.restore();

    for (let i = 0; i < 5; i++) {
      const s = nameSlips[i];
      if (dt > 0) {
        s.y += s.vy * dt;
        s.x += (s.vx + Math.sin(t * s.swayFreq + s.phase) * 0.008) * dt;
        s.rot += s.vRot * dt;
        if (s.y < 0.04 || s.x < 0.52 || s.x > 0.99) {
          s.y = 0.86 + rand() * 0.08;
          s.x = 0.64 + rand() * 0.30;
        }
      }
      drawNameSlip(s, t, true, 0.70);
    }
  };

  // 绘制四芒菱形星芒（基德单片眼镜与飞牌反光复用）
  const drawDiamondGlint = (x: number, y: number, radius: number, alpha: number, rgb = "226, 240, 255") => {
    if (!ctx || alpha <= 0.01) return;
    ctx.save();
    ctx.translate(x, y);
    const halo = ctx.createRadialGradient(0, 0, 0, 0, 0, radius * 0.72);
    halo.addColorStop(0, `rgba(255, 255, 255, ${(alpha * 0.92).toFixed(3)})`);
    halo.addColorStop(0.28, `rgba(${rgb}, ${(alpha * 0.52).toFixed(3)})`);
    halo.addColorStop(1, `rgba(${rgb}, 0)`);
    ctx.fillStyle = halo;
    ctx.beginPath();
    ctx.arc(0, 0, radius * 0.72, 0, Math.PI * 2);
    ctx.fill();

    // 十字主星芒 + 45° 细副芒
    const spike = (len: number, thick: number, a: number) => {
      ctx.fillStyle = `rgba(242, 249, 255, ${a.toFixed(3)})`;
      ctx.beginPath();
      ctx.moveTo(0, -len);
      ctx.quadraticCurveTo(thick * 0.35, -thick * 0.35, len, 0);
      ctx.quadraticCurveTo(thick * 0.35, thick * 0.35, 0, len);
      ctx.quadraticCurveTo(-thick * 0.35, thick * 0.35, -len, 0);
      ctx.quadraticCurveTo(-thick * 0.35, -thick * 0.35, 0, -len);
      ctx.closePath();
      ctx.fill();
    };
    spike(radius, Math.max(1.2, radius * 0.085), alpha * 0.92);
    ctx.rotate(Math.PI / 4);
    spike(radius * 0.42, Math.max(0.9, radius * 0.055), alpha * 0.52);
    ctx.restore();
  };

  // 怪盗基德 · 月下の奇術師：GPU WebGL 双层 3D 披风错层翻卷 + 碎发与西装下摆联动 + 明月银辉 + 夜雾 + 探照灯 + 牌尖礼帽星芒 + 3D 翻转扑克飞牌 + 白鸽落羽
  const drawKidDark = (t: number, dt: number, glActive: boolean) => {
    if (!ctx) return;
    ctx.clearRect(0, 0, width, height);

    const IMG_W = 1344;
    const IMG_H = 756;
    const scale = Math.min(width / IMG_W, height / IMG_H);
    const ox = width - IMG_W * scale;
    const oy = height - IMG_H * scale;
    const isSession = Boolean(canvas.parentElement?.classList.contains("app-in-session"));
    const isNarrow = width < 1120;
    const reduced = Boolean(reducedMotionQuery?.matches);

    const [baseOpacity, nextKidEl] = readBackdropOpacity(kidBackdropEl, ".kid-dark-backdrop", isSession ? 0.28 : 0.84);
    kidBackdropEl = nextKidEl;
    const fxScale = isSession ? Math.min(0.76, Math.max(0.38, baseOpacity * 1.18)) : isNarrow ? 0.62 : 1.0;

    // 0. 右下款识留白柔雾（WebGL 接管底图时同步保护右下签名清晰度）
    if (glActive && baseOpacity > 0.02) {
      ctx.save();
      ctx.translate(width - 130, height - 42);
      ctx.scale(1, 168 / 430);
      const vg = ctx.createRadialGradient(0, 0, 0, 0, 0, 430);
      vg.addColorStop(0, `rgba(8, 16, 29, ${(0.86 * baseOpacity).toFixed(3)})`);
      vg.addColorStop(0.5, `rgba(8, 16, 29, ${(0.56 * baseOpacity).toFixed(3)})`);
      vg.addColorStop(1, "rgba(8, 16, 29, 0)");
      ctx.fillStyle = vg;
      ctx.beginPath();
      ctx.arc(0, 0, 430, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
    }

    // 1. 硕大满月呼吸银辉光晕（精准锚定原画圆月中心 976, 244）
    const moonX = ox + 976 * scale;
    const moonY = oy + 244 * scale;
    const moonPulse = 0.88 + 0.12 * Math.sin(t * 0.42);
    const moonHalo = ctx.createRadialGradient(moonX, moonY, 92 * scale, moonX, moonY, 410 * scale);
    moonHalo.addColorStop(0, `rgba(214, 232, 255, ${(0.18 * moonPulse * fxScale).toFixed(4)})`);
    moonHalo.addColorStop(0.38, `rgba(104, 152, 232, ${(0.088 * moonPulse * fxScale).toFixed(4)})`);
    moonHalo.addColorStop(1, "rgba(8, 16, 29, 0)");
    ctx.fillStyle = moonHalo;
    ctx.fillRect(moonX - 410 * scale, moonY - 410 * scale, 820 * scale, 820 * scale);

    // 1.5 飘过哥特尖塔的轻薄夜雾（同风场缓行）
    for (const m of kidMists) {
      if (dt > 0 && !reduced) {
        m.x += m.speed * (0.60 + conanWind * 1.05) * dt;
        if (m.x > 1.16) m.x = 0.46;
      }
      const mx = m.x * width;
      const my = m.y * height;
      const rx = m.rx * scale;
      const ry = m.ry * scale;
      const fadeL = Math.min(1, Math.max(0, (m.x - 0.48) / 0.16));
      const ma = m.alpha * fadeL * fxScale;
      if (ma <= 0.005) continue;
      ctx.save();
      ctx.translate(mx, my);
      ctx.scale(1, ry / Math.max(1, rx));
      const mg = ctx.createRadialGradient(0, 0, 0, 0, 0, rx);
      mg.addColorStop(0, `rgba(130, 165, 214, ${ma.toFixed(4)})`);
      mg.addColorStop(0.55, `rgba(74, 104, 152, ${(ma * 0.45).toFixed(4)})`);
      mg.addColorStop(1, "rgba(8, 16, 29, 0)");
      ctx.fillStyle = mg;
      ctx.beginPath();
      ctx.arc(0, 0, rx, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
    }

    // 2. 远景两道慢扫都会探照灯（低浓度丝绒氛围光，烘托警视厅夜幕而不刺眼）
    ctx.save();
    ctx.globalCompositeOperation = "screen";
    const beams = [
      { bx: width * 0.70, by: height * 1.06, base: -1.24, swing: 0.14, freq: 0.21, phase: 0.4, spread: 0.075, alpha: 0.052 },
      { bx: width * 0.94, by: height * 1.06, base: -1.90, swing: 0.13, freq: 0.17, phase: 2.2, spread: 0.068, alpha: 0.044 },
    ];
    for (const b of beams) {
      const ang = b.base + Math.sin(t * b.freq + b.phase) * b.swing;
      const len = Math.max(width, height) * 1.15;
      const x1 = b.bx + Math.cos(ang - b.spread) * len;
      const y1 = b.by + Math.sin(ang - b.spread) * len;
      const x2 = b.bx + Math.cos(ang + b.spread) * len;
      const y2 = b.by + Math.sin(ang + b.spread) * len;
      const bg = ctx.createLinearGradient(b.bx, b.by, (x1 + x2) * 0.5, (y1 + y2) * 0.5);
      bg.addColorStop(0, `rgba(126, 174, 248, ${(b.alpha * fxScale).toFixed(4)})`);
      bg.addColorStop(0.55, `rgba(176, 210, 255, ${(b.alpha * 0.55 * fxScale).toFixed(4)})`);
      bg.addColorStop(1, "rgba(176, 210, 255, 0)");
      ctx.fillStyle = bg;
      ctx.beginPath();
      ctx.moveTo(b.bx, b.by);
      ctx.lineTo(x1, y1);
      ctx.lineTo(x2, y2);
      ctx.closePath();
      ctx.fill();
    }

    // 3. 精准像素锚定：右手夹持的黑桃扑克牌尖(1192, 366) 与 左手压檐白礼帽(932, 166) 周期性星芒闪烁
    if (!isSession || baseOpacity >= 0.42) {
      const glintMul = isSession ? 0.58 : isNarrow ? 0.65 : 1;
      const cardX = ox + 1192 * scale;
      const cardY = oy + 366 * scale;
      const cardWave = Math.pow(Math.max(0, Math.sin(t * 0.54)), 10);
      const cardAlpha = (0.16 + 0.80 * cardWave) * glintMul;
      drawDiamondGlint(cardX, cardY, (16 + 26 * cardWave) * scale, cardAlpha, "210, 232, 255");

      const brimX = ox + 932 * scale;
      const brimY = oy + 166 * scale;
      const brimWave = Math.pow(Math.max(0, Math.sin(t * 0.54 + 2.65)), 12);
      if (brimWave > 0.02) {
        drawDiamondGlint(brimX, brimY, (12 + 20 * brimWave) * scale, brimWave * 0.82 * glintMul, "228, 242, 255");
      }
    }

    // 4. 月影魔术微星（银白 / 宝石蓝 / 极少绯红红心微芒）
    for (const sp of kidSparkles) {
      const px = sp.x * width;
      const py = sp.y * height;
      const pulse = Math.pow(0.5 + 0.5 * Math.sin(t * sp.pulseFreq + sp.phase), 2.6);
      const fadeL = Math.min(1, Math.max(0, (sp.x - 0.52) / 0.14));
      const a = (0.08 + 0.76 * pulse) * fadeL * fxScale;
      if (a <= 0.04) continue;
      const rgb = sp.tint === 2 ? "238, 102, 122" : sp.tint === 1 ? "128, 178, 255" : "228, 240, 255";
      const r = sp.r * (2.6 + 2.2 * pulse);
      const sg = ctx.createRadialGradient(px, py, 0, px, py, r);
      sg.addColorStop(0, `rgba(255, 255, 255, ${(a * 0.92).toFixed(3)})`);
      sg.addColorStop(0.35, `rgba(${rgb}, ${(a * 0.42).toFixed(3)})`);
      sg.addColorStop(1, `rgba(${rgb}, 0)`);
      ctx.fillStyle = sg;
      ctx.beginPath();
      ctx.arc(px, py, r, 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.restore();

    // 剪影温柔避让遮罩：飞牌与白羽环绕明月与白披风起舞，不遮乱纯白高礼帽与肩背轮廓
    const faceX = ox + 980 * scale;
    const faceY = oy + 220 * scale;
    const faceSafe = (px: number, py: number) => {
      const d = Math.hypot(px - faceX, py - faceY) / Math.max(1, 120 * scale);
      return Math.min(1, Math.max(0, (d - 0.82) / 0.55));
    };

    // 5. 3D 翻转扑克飞牌（与披风夜风同向加速：象牙白花色牌面 ⇄ 皇家蓝银框牌背）
    const kidWindBoost = 0.65 + conanWind * 1.15;
    for (const c of kidCards) {
      if (dt > 0 && !reduced) {
        c.x += (-c.vx * 0.55 * kidWindBoost + Math.sin(t * c.swayFreq + c.phase) * 0.008) * dt;
        c.y += (c.vy + Math.cos(t * c.swayFreq * 0.75 + c.phase) * 0.006) * dt;
        c.rot += c.vRot * kidWindBoost * dt;
        if (c.x > 1.03 || c.y > 0.92 || c.y < 0.03) {
          c.x = 0.54 + rand() * 0.16;
          c.y = 0.08 + rand() * 0.62;
        }
      }
      const px = c.x * width;
      const py = c.y * height;
      const fadeL = Math.min(1, Math.max(0, (c.x - 0.53) / 0.12));
      const fadeR = Math.min(1, Math.max(0, (1.02 - c.x) / 0.08));
      const fadeB = Math.min(1, Math.max(0, (0.91 - c.y) / 0.14));
      const a = fadeL * fadeR * fadeB * faceSafe(px, py) * (isSession ? 0.44 * fxScale : 0.78);
      if (a <= 0.04) continue;

      const flip = Math.cos(t * c.flipFreq + c.phase);
      const scaleX = Math.max(0.08, Math.abs(flip));
      const front = flip >= 0;
      const hw = c.w * 0.5;
      const hh = c.h * 0.5;

      ctx.save();
      ctx.translate(px, py);
      ctx.rotate(c.rot);
      ctx.scale(scaleX, 1);
      ctx.globalAlpha = a;

      // 卡片底形
      ctx.beginPath();
      ctx.roundRect(-hw, -hh, c.w, c.h, 2.6);
      if (front) {
        ctx.fillStyle = "#f2f6ff";
        ctx.fill();
        ctx.strokeStyle = "rgba(148, 178, 224, 0.75)";
        ctx.lineWidth = 0.85;
        ctx.stroke();

        // 中心迷你花色（红方片 / 红桃 / 黑桃 / 梅花）
        const isRed = c.suit === 1 || c.suit === 2;
        ctx.fillStyle = isRed ? "#d63f54" : "#182848";
        ctx.beginPath();
        if (c.suit === 1) {
          ctx.moveTo(0, -4.2);
          ctx.lineTo(3.2, 0);
          ctx.lineTo(0, 4.2);
          ctx.lineTo(-3.2, 0);
        } else {
          ctx.arc(0, 0, 2.7, 0, Math.PI * 2);
        }
        ctx.closePath();
        ctx.fill();
        // 对角角标点
        ctx.fillRect(-hw + 2.2, -hh + 2.2, 1.8, 2.4);
        ctx.fillRect(hw - 4.0, hh - 4.6, 1.8, 2.4);
      } else {
        ctx.fillStyle = "#193973";
        ctx.fill();
        ctx.strokeStyle = "rgba(216, 232, 255, 0.82)";
        ctx.lineWidth = 0.9;
        ctx.stroke();
        ctx.strokeStyle = "rgba(156, 194, 252, 0.65)";
        ctx.lineWidth = 0.65;
        ctx.strokeRect(-hw + 2.4, -hh + 2.4, c.w - 4.8, c.h - 4.8);
        ctx.fillStyle = "rgba(230, 242, 255, 0.85)";
        ctx.beginPath();
        ctx.moveTo(0, -3.2);
        ctx.lineTo(2.4, 0);
        ctx.lineTo(0, 3.2);
        ctx.lineTo(-2.4, 0);
        ctx.closePath();
        ctx.fill();
      }
      ctx.restore();
    }

    // 6. 飘落白鸽羽毛（舒缓钟摆摇曳 + 随阵风同向轻掠）
    for (const f of kidFeathers) {
      if (dt > 0 && !reduced) {
        f.x += (-f.vx * 0.95 * kidWindBoost + Math.sin(t * f.swayFreq + f.phase) * f.swayAmp) * dt;
        f.y += f.vy * dt;
        if (f.y > 0.92 || f.x > 1.03) {
          f.x = 0.54 + rand() * 0.28;
          f.y = 0.04 + rand() * 0.26;
        }
      }
      const px = f.x * width;
      const py = f.y * height;
      const fadeL = Math.min(1, Math.max(0, (f.x - 0.53) / 0.12));
      const fadeR = Math.min(1, Math.max(0, (1.02 - f.x) / 0.08));
      const fadeB = Math.min(1, Math.max(0, (0.92 - f.y) / 0.15));
      const a = fadeL * fadeR * fadeB * faceSafe(px, py) * (isSession ? 0.42 * fxScale : 0.72);
      if (a <= 0.04) continue;

      const rock = Math.sin(t * f.swayFreq + f.phase) * 0.42;
      const half = f.len * 0.5;
      ctx.save();
      ctx.translate(px, py);
      ctx.rotate(f.rot + rock);
      ctx.globalAlpha = a;

      // 羽毛柔白轮廓
      const fg = ctx.createLinearGradient(-half, 0, half, 0);
      fg.addColorStop(0, "rgba(218, 232, 255, 0.25)");
      fg.addColorStop(0.35, "rgba(244, 249, 255, 0.92)");
      fg.addColorStop(0.85, "rgba(232, 242, 255, 0.78)");
      fg.addColorStop(1, "rgba(196, 218, 250, 0.12)");
      ctx.fillStyle = fg;
      ctx.beginPath();
      ctx.moveTo(-half, 0);
      ctx.quadraticCurveTo(-half * 0.1, -f.len * 0.24, half, -f.len * 0.04);
      ctx.quadraticCurveTo(half * 0.15, f.len * 0.20, -half, 0);
      ctx.closePath();
      ctx.fill();

      // 细羽轴
      ctx.strokeStyle = "rgba(255, 255, 255, 0.65)";
      ctx.lineWidth = 0.7;
      ctx.beginPath();
      ctx.moveTo(-half * 1.12, 0.2);
      ctx.quadraticCurveTo(0, -f.len * 0.04, half * 0.92, -f.len * 0.02);
      ctx.stroke();
      ctx.restore();
    }
  };

  // 绘制六瓣冰晶雪花（灰原哀 · 霁雪初晴专属，单路径批绘制降低 2D 渲染开销）
  const drawSnowCrystal = (x: number, y: number, r: number, rot: number, alpha: number, rgb: string) => {
    if (!ctx || alpha <= 0.02) return;
    ctx.save();
    ctx.translate(x, y);
    ctx.rotate(rot);
    ctx.strokeStyle = `rgba(${rgb}, ${alpha.toFixed(3)})`;
    ctx.lineWidth = Math.max(0.75, r * 0.11);
    ctx.lineCap = "round";
    const b1 = r * 0.56;
    const b2 = r * 0.30;
    const bx = b2 * 0.68;
    const by = b1 + b2 * 0.62;
    ctx.beginPath();
    for (let k = 0; k < 6; k++) {
      const a = (k * Math.PI) / 3;
      const cs = Math.cos(a);
      const sn = Math.sin(a);
      ctx.moveTo(0, 0);
      ctx.lineTo(sn * r, -cs * r);
      const mx = sn * b1;
      const my = -cs * b1;
      ctx.moveTo(mx, my);
      ctx.lineTo(-bx * cs + by * sn, -bx * sn - by * cs);
      ctx.moveTo(mx, my);
      ctx.lineTo(bx * cs + by * sn, bx * sn - by * cs);
    }
    ctx.stroke();
    ctx.fillStyle = `rgba(255, 255, 255, ${(alpha * 0.95).toFixed(3)})`;
    ctx.beginPath();
    ctx.arc(0, 0, Math.max(0.9, r * 0.16), 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  };

  // 灰原哀 · 霁雪初晴：GPU WebGL 三层 Live2D 分离短发 + 白大褂与百褶裙独立开合 + 雪枝瓶花弧摆 + 初晴棱光束 + 水晶棱镜色散 + 六瓣细雪与冬花瓣
  const drawHaibaraLight = (t: number, dt: number, glActive: boolean) => {
    if (!ctx) return;
    ctx.clearRect(0, 0, width, height);

    const IMG_W = 1344;
    const IMG_H = 756;
    const scale = Math.min(width / IMG_W, height / IMG_H);
    const ox = width - IMG_W * scale;
    const oy = height - IMG_H * scale;
    const isSession = Boolean(canvas.parentElement?.classList.contains("app-in-session"));
    const isNarrow = width < 1120;
    const reduced = Boolean(reducedMotionQuery?.matches);

    const [baseOpacity, nextHaiEl] = readBackdropOpacity(haibaraBackdropEl, ".haibara-light-backdrop", isSession ? 0.28 : 0.72);
    haibaraBackdropEl = nextHaiEl;
    const fxScale = isSession ? Math.min(0.74, Math.max(0.36, baseOpacity * 1.18)) : isNarrow ? 0.60 : 1.0;

    // 0. 右下款识留白柔雾（WebGL 接管底图时同步保护右下签名清晰度）
    if (glActive && baseOpacity > 0.02) {
      ctx.save();
      ctx.translate(width - 130, height - 42);
      ctx.scale(1, 168 / 430);
      const vg = ctx.createRadialGradient(0, 0, 0, 0, 0, 430);
      vg.addColorStop(0, `rgba(244, 245, 250, ${(0.94 * baseOpacity).toFixed(3)})`);
      vg.addColorStop(0.48, `rgba(244, 245, 250, ${(0.78 * baseOpacity).toFixed(3)})`);
      vg.addColorStop(1, "rgba(244, 245, 250, 0)");
      ctx.fillStyle = vg;
      ctx.beginPath();
      ctx.arc(0, 0, 430, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
    }

    // 1. 右侧破晓晨曦暖金与冰蓝天光呼吸晕（精准锚定远空日出方向 1265, 315）
    const dawnPulse = 0.88 + 0.12 * Math.sin(t * 0.36);
    const dawnX = ox + 1265 * scale;
    const dawnY = oy + 315 * scale;
    const radius = Math.max(width * 0.40, height * 0.58);
    const dawnGlow = ctx.createRadialGradient(dawnX, dawnY, 0, dawnX, dawnY, radius);
    dawnGlow.addColorStop(0, `rgba(255, 240, 210, ${(0.24 * dawnPulse * fxScale).toFixed(4)})`);
    dawnGlow.addColorStop(0.36, `rgba(176, 212, 246, ${(0.11 * dawnPulse * fxScale).toFixed(4)})`);
    dawnGlow.addColorStop(0.72, `rgba(196, 182, 232, ${(0.055 * dawnPulse * fxScale).toFixed(4)})`);
    dawnGlow.addColorStop(1, "rgba(244, 245, 250, 0)");
    ctx.fillStyle = dawnGlow;
    ctx.fillRect(dawnX - radius, dawnY - radius, radius * 2, radius * 2);

    // 3 缕斜拂过雪枝与白大褂的轻盈晨曦棱光束
    const shafts = [
      { x0: 1240, y0: -20, w: 72, len: 740, rgb: "168, 210, 248", a: 0.10, freq: 0.30, ph: 0.2 },
      { x0: 1320, y0: 60, w: 62, len: 700, rgb: "244, 218, 174", a: 0.095, freq: 0.25, ph: 1.8 },
      { x0: 1140, y0: -30, w: 52, len: 680, rgb: "184, 166, 228", a: 0.078, freq: 0.28, ph: 3.1 },
    ];
    ctx.save();
    for (const s of shafts) {
      const drift = Math.sin(t * s.freq + s.ph) * 14 * scale;
      const sx = ox + s.x0 * scale + drift;
      const sy = oy + s.y0 * scale;
      const ang = 2.26 + Math.sin(t * s.freq * 0.7 + s.ph) * 0.018;
      const ex = sx + Math.cos(ang) * s.len * scale;
      const ey = sy + Math.sin(ang) * s.len * scale;
      const breathe = 0.72 + 0.28 * Math.sin(t * s.freq * 1.15 + s.ph);
      const sg = ctx.createLinearGradient(sx, sy, ex, ey);
      sg.addColorStop(0, `rgba(${s.rgb}, ${(s.a * breathe * fxScale).toFixed(4)})`);
      sg.addColorStop(0.55, `rgba(${s.rgb}, ${(s.a * 0.44 * breathe * fxScale).toFixed(4)})`);
      sg.addColorStop(1, `rgba(${s.rgb}, 0)`);
      ctx.strokeStyle = sg;
      ctx.lineWidth = s.w * scale;
      ctx.lineCap = "round";
      ctx.beginPath();
      ctx.moveTo(sx, sy);
      ctx.lineTo(ex, ey);
      ctx.stroke();
    }
    ctx.restore();

    // 2. 精准像素锚定：石栏水晶棱镜(1124, 456) 彩虹微色散 + 锥形瓶水面清辉(1186, 440)
    if (!isSession || baseOpacity >= 0.40) {
      const pMul = isSession ? 0.62 : isNarrow ? 0.65 : 1;
      const prismX = ox + 1124 * scale;
      const prismY = oy + 456 * scale;
      const pWave = 0.5 + 0.5 * Math.sin(t * 0.68);
      const disp = ctx.createLinearGradient(
        prismX - 54 * scale,
        prismY + 14 * scale,
        prismX + 34 * scale,
        prismY - 10 * scale,
      );
      disp.addColorStop(0, "rgba(116, 198, 240, 0)");
      disp.addColorStop(0.28, `rgba(118, 196, 242, ${(0.24 * (0.65 + 0.35 * pWave) * pMul).toFixed(3)})`);
      disp.addColorStop(0.54, `rgba(166, 138, 224, ${(0.21 * (0.65 + 0.35 * pWave) * pMul).toFixed(3)})`);
      disp.addColorStop(0.78, `rgba(244, 200, 132, ${(0.20 * (0.65 + 0.35 * pWave) * pMul).toFixed(3)})`);
      disp.addColorStop(1, "rgba(244, 200, 132, 0)");
      ctx.save();
      ctx.fillStyle = disp;
      ctx.beginPath();
      ctx.ellipse(prismX - 10 * scale, prismY + 6 * scale, 48 * scale, 15 * scale, -0.14, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();

      // 水晶顶角偶发清透菱形星芒
      const starPulse = Math.pow(Math.max(0, Math.sin(t * 0.58 + 0.7)), 10);
      const starAlpha = (0.24 + 0.72 * starPulse) * pMul;
      drawDiamondGlint(prismX, prismY - 24 * scale, (11 + 16 * starPulse) * scale, starAlpha, "166, 198, 248");

      // 锥形瓶水面晨光微闪
      const flaskX = ox + 1186 * scale;
      const flaskY = oy + 440 * scale;
      const flaskPulse = Math.pow(Math.max(0, Math.sin(t * 0.58 + 3.4)), 12);
      if (flaskPulse > 0.02) {
        drawDiamondGlint(flaskX, flaskY, (9 + 12 * flaskPulse) * scale, flaskPulse * 0.72 * pMul, "236, 212, 178");
      }
    }

    // 灰原哀短发与肩背轮廓柔和避让遮罩
    const hairX = ox + 912 * scale;
    const hairY = oy + 215 * scale;
    const silSafe = (px: number, py: number) => {
      const d = Math.hypot(px - hairX, py - hairY) / Math.max(1, 118 * scale);
      return Math.min(1, Math.max(0, (d - 0.82) / 0.45));
    };

    // 3. 六瓣微晶细雪（在右侧初晴天光间随晨风轻盈慢落）
    const haiWindBoost = 0.62 + conanWind * 1.25;
    for (const fl of haibaraFlakes) {
      if (dt > 0 && !reduced) {
        fl.x += (fl.vx * haiWindBoost + Math.sin(t * fl.swayFreq + fl.phase) * fl.swayAmp) * dt;
        fl.y += fl.vy * dt;
        fl.rot += fl.vRot * dt;
        if (fl.y > 0.92 || fl.x < 0.52) {
          fl.x = 0.62 + rand() * 0.37;
          fl.y = 0.02 + rand() * 0.18;
        }
      }
      const px = fl.x * width;
      const py = fl.y * height;
      const fadeL = Math.min(1, Math.max(0, (fl.x - 0.52) / 0.14));
      const fadeB = Math.min(1, Math.max(0, (0.92 - fl.y) / 0.14));
      const shimmer = 0.72 + 0.28 * Math.sin(t * 1.4 + fl.phase);
      const a = fadeL * fadeB * silSafe(px, py) * shimmer * (isSession ? 0.48 * fxScale : 0.62);
      if (a <= 0.04) continue;
      const rgb = fl.tint === 1 ? "132, 112, 188" : fl.tint === 2 ? "158, 192, 228" : "92, 148, 206";
      drawSnowCrystal(px, py, fl.r, fl.rot, a, rgb);
    }

    // 4. 自右上雪枝随晨风轻落的淡白微紫冬花瓣（同风场加速）
    for (const pt of haibaraPetals) {
      if (dt > 0 && !reduced) {
        pt.x += (pt.vx * haiWindBoost + Math.sin(t * pt.swayFreq + pt.phase) * pt.swayAmp) * dt;
        pt.y += pt.vy * dt;
        pt.rot += pt.vRot * dt;
        if (pt.y > 0.88 || pt.x < 0.55) {
          pt.x = 0.82 + rand() * 0.17;
          pt.y = 0.08 + rand() * 0.22;
        }
      }
      const px = pt.x * width;
      const py = pt.y * height;
      const fadeL = Math.min(1, Math.max(0, (pt.x - 0.55) / 0.14));
      const fadeB = Math.min(1, Math.max(0, (0.88 - pt.y) / 0.16));
      const a = fadeL * fadeB * silSafe(px, py) * (isSession ? 0.48 * fxScale : 0.68);
      if (a <= 0.04) continue;
      const flip = 0.42 + 0.58 * Math.abs(Math.cos(t * pt.flipFreq + pt.phase));
      ctx.save();
      ctx.translate(px, py);
      ctx.rotate(pt.rot);
      ctx.scale(1, flip);
      ctx.fillStyle = `rgba(232, 226, 248, ${a.toFixed(3)})`;
      ctx.strokeStyle = `rgba(148, 134, 194, ${(a * 0.55).toFixed(3)})`;
      ctx.lineWidth = 0.7;
      ctx.beginPath();
      ctx.moveTo(0, -pt.size);
      ctx.bezierCurveTo(pt.size * 0.85, -pt.size * 0.35, pt.size * 0.72, pt.size * 0.65, 0, pt.size);
      ctx.bezierCurveTo(-pt.size * 0.72, pt.size * 0.65, -pt.size * 0.85, -pt.size * 0.35, 0, -pt.size);
      ctx.closePath();
      ctx.fill();
      ctx.stroke();
      ctx.restore();
    }

    // 5. 晨光棱镜雪尘微粒
    for (const m of haibaraMotes) {
      if (dt > 0) {
        m.x += (m.vx + Math.sin(t * 0.52 + m.phase) * 0.004) * dt;
        m.y += m.vy * dt;
        if (m.y > 0.90 || m.x < 0.52) {
          m.x = 0.60 + rand() * 0.38;
          m.y = 0.04 + rand() * 0.30;
        }
      }
      const px = m.x * width;
      const py = m.y * height;
      const fadeL = Math.min(1, Math.max(0, (m.x - 0.52) / 0.14));
      const fadeB = Math.min(1, Math.max(0, (0.90 - m.y) / 0.14));
      const pulse = 0.45 + 0.55 * Math.sin(t * m.pulseFreq + m.phase);
      const a = fadeL * fadeB * silSafe(px, py) * pulse * (isSession ? 0.44 * fxScale : 0.56);
      if (a <= 0.04) continue;
      const rgb = m.prism ? "148, 128, 208" : "104, 162, 222";
      const halo = ctx.createRadialGradient(px, py, 0, px, py, m.r * 3.2);
      halo.addColorStop(0, `rgba(255, 255, 255, ${(a * 0.95).toFixed(3)})`);
      halo.addColorStop(0.45, `rgba(${rgb}, ${(a * 0.52).toFixed(3)})`);
      halo.addColorStop(1, `rgba(${rgb}, 0)`);
      ctx.fillStyle = halo;
      ctx.beginPath();
      ctx.arc(px, py, m.r * 3.2, 0, Math.PI * 2);
      ctx.fill();
    }
  };

  const stopLoop = () => {
    if (rafId) {
      window.cancelAnimationFrame(rafId);
      rafId = 0;
    }
  };

  const renderFrame = (mode: AmbientBackdropMode, dt: number) => {
    if (isWindowResizing()) return;
    const conan = mode === "kid-dark" || mode === "haibara-light";
    if (!syncSize(conan)) return;
    if (conan) {
      const reduced = Boolean(reducedMotionQuery?.matches);
      if (!reduced) stepConanWind(simTime, dt);
      const phase = mode === "kid-dark" ? conanKidPhase : conanHaiPhase;
      const ready = conanGl?.render(mode, width, height, conanWind, phase, reduced, conanWindV) ?? false;

      // 独立更新低速粒子层，累积实际经过的时间，避免降帧后雪花和飞牌减速。
      const elapsed = simTime - lastConanFxTime;
      if (dt > 0 && elapsed * 1000 < MIN_FRAME_MS) return;
      const fxDt = dt > 0 && lastConanFxTime > 0 ? elapsed : dt;
      lastConanFxTime = simTime;
      if (mode === "kid-dark") drawKidDark(simTime, fxDt, ready);
      else drawHaibaraLight(simTime, fxDt, ready);
      return;
    }
    conanGl?.release();
    if (mode === "zhaolie-dark") drawZhaolieDark(simTime, dt);
    else if (mode === "zhaolie-light") drawZhaolieLight(simTime, dt);
    else if (mode === "gujian-light") drawGujianLight(simTime, dt);
    else if (mode === "nanyuan-light") drawNanyuanLight(simTime, dt);
    else if (mode === "nyanko-light") drawNyankoLight(simTime, dt);
    else drawNyankoDark(simTime, dt);
  };

  const tick = (now: number) => {
    rafId = 0;
    if (disposed || document.hidden) return;
    const mode = activeMode();
    if (!mode) {
      releaseCanvas();
      return;
    }
    // 首页优先保证发梢与衣摆流畅。进入会话后背景淡出，降低绘制频率给聊天和滚动留出余量。
    const conan = mode === "kid-dark" || mode === "haibara-light";
    const frameMinMs = conan && !canvas.parentElement?.classList.contains("app-in-session") ? 12 : MIN_FRAME_MS;
    if (isWindowResizing()) {
      rafId = window.requestAnimationFrame(tick);
      return;
    }
    if (lastPaintTs === 0 || now - lastPaintTs >= frameMinMs) {
      const dt = lastPaintTs === 0 ? 0 : Math.min(0.06, Math.max(0.001, (now - lastPaintTs) / 1000));
      lastPaintTs = now;
      simTime += dt;
      renderFrame(mode, dt);
    }
    if (!reducedMotionQuery?.matches) {
      rafId = window.requestAnimationFrame(tick);
    }
  };

  const syncLifecycle = () => {
    stopLoop();
    if (disposed || document.hidden) return;
    const mode = activeMode();
    if (!mode) {
      releaseCanvas();
      return;
    }
    lastPaintTs = 0;
    renderFrame(mode, 0);
    if (!reducedMotionQuery?.matches) {
      rafId = window.requestAnimationFrame(tick);
    }
  };

  const onResize = () => {
    if (resizeTimer !== undefined) window.clearTimeout(resizeTimer);
    resizeTimer = window.setTimeout(() => {
      resizeTimer = undefined;
      const mode = activeMode();
      if (!disposed && !document.hidden && mode) {
        renderFrame(mode, 0);
      }
    }, WINDOW_RESIZE_SETTLE_MS + 40);
  };

  const mo = new MutationObserver(syncLifecycle);
  mo.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
  window.addEventListener("resize", onResize);
  document.addEventListener("visibilitychange", syncLifecycle);
  reducedMotionQuery?.addEventListener("change", syncLifecycle);
  syncLifecycle();

  return () => {
    disposed = true;
    stopLoop();
    conanGl?.dispose();
    if (resizeTimer !== undefined) window.clearTimeout(resizeTimer);
    mo.disconnect();
    window.removeEventListener("resize", onResize);
    document.removeEventListener("visibilitychange", syncLifecycle);
    reducedMotionQuery?.removeEventListener("change", syncLifecycle);
  };
}
