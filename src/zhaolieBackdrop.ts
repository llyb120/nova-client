/**
 * 历史主题实时动态光影画布引擎（每套皮肤各自拥有独立物理与气质，绝不重样）：
 * - zhaolie-dark（烈火玄曜 · 其志烈烈）：底部破晓微光晕 + 羽化上升热流 + 细碎微升星火星尘
 * - zhaolie-light（晨曦昭明 · 其德昭昭）：右上暖金旭日辉光 + 左下清朗青岚 + 斜向晨曦丁达尔光束 + 四芒星微尘
 * - gujian-light（故剑 · 缣帛素诏）：右侧 3D 翻转微闪的汉简鎏金箔微粒 + 极轻袅娜篆烟轻岚
 * - nanyuan-light（南园 · 烟雨少陵）：自右上花枝微风慢落的半透明海棠绯花瓣 + 极细腻斜织青岚烟雨丝
 *
 * 性能护栏：仅在以上 4 套动态主题激活且窗口可见时运行动画，切走主题立即停止 RAF 并释放画布像素；
 * 遵循 prefers-reduced-motion（开启减弱动态效果时仅绘制单帧静景）。
 */

export type AmbientBackdropMode =
  | "zhaolie-dark"
  | "zhaolie-light"
  | "gujian-light"
  | "nanyuan-light";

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

export function mountZhaolieBackdrop(canvas: HTMLCanvasElement): () => void {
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
    return t === "zhaolie-dark" || t === "zhaolie-light" || t === "gujian-light" || t === "nanyuan-light"
      ? t
      : null;
  };

  const syncSize = () => {
    const w = window.innerWidth;
    const h = window.innerHeight;
    if (!w || !h || !ctx) return false;
    const dpr = Math.min(window.devicePixelRatio || 1, 1.5);
    const pw = Math.max(1, Math.round(w * dpr));
    const ph = Math.max(1, Math.round(h * dpr));
    if (canvas.width !== pw || canvas.height !== ph) {
      canvas.width = pw;
      canvas.height = ph;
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

  const stopLoop = () => {
    if (rafId) {
      window.cancelAnimationFrame(rafId);
      rafId = 0;
    }
  };

  const renderFrame = (mode: AmbientBackdropMode, dt: number) => {
    if (!syncSize()) return;
    if (mode === "zhaolie-dark") drawZhaolieDark(simTime, dt);
    else if (mode === "zhaolie-light") drawZhaolieLight(simTime, dt);
    else if (mode === "gujian-light") drawGujianLight(simTime, dt);
    else drawNanyuanLight(simTime, dt);
  };

  const tick = (now: number) => {
    rafId = 0;
    if (disposed || document.hidden) return;
    const mode = activeMode();
    if (!mode) {
      releaseCanvas();
      return;
    }
    if (lastPaintTs === 0 || now - lastPaintTs >= MIN_FRAME_MS) {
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
    }, 100);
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
    if (resizeTimer !== undefined) window.clearTimeout(resizeTimer);
    mo.disconnect();
    window.removeEventListener("resize", onResize);
    document.removeEventListener("visibilitychange", syncLifecycle);
    reducedMotionQuery?.removeEventListener("change", syncLifecycle);
  };
}
