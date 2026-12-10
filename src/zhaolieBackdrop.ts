/**
 * 汉昭烈帝主题实时动态光影画布引擎：
 * - zhaolie-dark（烈火玄曜 · 其志烈烈）：底部破晓微光晕 + 羽化上升热流 + 细碎微升星火星尘
 * - zhaolie-light（晨曦昭明 · 其德昭昭）：右上暖金旭日辉光 + 左下清朗青岚 + 斜向晨曦丁达尔光束 + 四芒星微尘
 *
 * 性能护栏：仅在 zhaolie 主题激活且窗口可见时运行动画，切走主题立即停止 RAF 并释放画布像素；
 * 遵循 prefers-reduced-motion（开启减弱动态效果时仅绘制单帧静景）。
 */

export type ZhaolieMode = "zhaolie-dark" | "zhaolie-light";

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

  const activeZhaolieMode = (): ZhaolieMode | null => {
    const t = document.documentElement.dataset.theme;
    return t === "zhaolie-dark" || t === "zhaolie-light" ? t : null;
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

  const drawDark = (t: number, dt: number) => {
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

  const drawLight = (t: number, dt: number) => {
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

  const stopLoop = () => {
    if (rafId) {
      window.cancelAnimationFrame(rafId);
      rafId = 0;
    }
  };

  const renderFrame = (mode: ZhaolieMode, dt: number) => {
    if (!syncSize()) return;
    if (mode === "zhaolie-dark") drawDark(simTime, dt);
    else drawLight(simTime, dt);
  };

  const tick = (now: number) => {
    rafId = 0;
    if (disposed || document.hidden) return;
    const mode = activeZhaolieMode();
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
    const mode = activeZhaolieMode();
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
      const mode = activeZhaolieMode();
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
