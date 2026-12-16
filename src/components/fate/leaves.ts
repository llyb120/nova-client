// The leaf and the painting share the same 1672 × 941 coordinates, including
// the transparent portrait canvas's object-fit crop.
const { sin, cos, exp, PI, min, max } = Math;
const cycle = 8, contact = 4.6;
const clamp = (t: number) => max(0, min(1, t));
const between = (a: number, b: number) => a + Math.random() * (b - a);
type Context = CanvasRenderingContext2D;

// Ease the wind to rest while gravity carries the leaf through the last few pixels.
export function windTime(t: number) {
  const phase = t % cycle - contact + .58;
  const start = Math.floor(t / cycle) * (cycle - .69) + contact - .58;
  if (phase < 0) return start + phase;
  if (phase < .15) return start + phase - phase * phase / .3;
  if (phase < .64) return start + .075;
  if (phase < .89) return start + .075 + (phase - .64) ** 2 / .5;
  return start + phase - .69;
}

// Follow the highlight in the painting. The contact point, moving glint and
// occlusion of the far fragment all use the same upper contour.
const curvature = .000165;
const rim = (x: number) => 569.9 + curvature * (x - 701) ** 2;
const slope = (x: number) => 2 * curvature * (x - 701);
const behind = new Path2D(`M0 0 H1672 V941 H0Z M293 610 Q309 597 340 ${rim(340)}`);
behind.quadraticCurveTo(653, rim(340) + 313 * slope(340), 966, rim(966));
behind.lineTo(966, 595);
behind.quadraticCurveTo(652, 568, 340, 602);
behind.closePath();

// Keep the last two fifths of the painted edge (x=293..966) clear of contacts.
const lastContactX = 700;

// A tall window can crop the tip out of the object-fit: cover painting.
// Check only at the start of a flight so a resize cannot move a falling leaf.
function visibleTip(canvas: HTMLCanvasElement, view: HTMLElement = canvas) {
  if (!view.isConnected || !view.clientHeight) return 360;
  const width = canvas.width, visible = view.clientWidth * canvas.height / view.clientHeight;
  if (visible >= width) return 360;
  const anchor = parseFloat(getComputedStyle(view).objectPosition) / 100;
  return max(360, min(lastContactX - 48, (width - visible) * anchor + 48));
}

// A brief reflection follows the existing curve without covering the leaf.
function reflection(ctx: Context, contactX: number, t: number) {
  if (t < 0 || t >= .54) return;
  ctx.save();
  const x = contactX + (contactX < 505 ? 80 : -80) * (t / .54) ** 2;
  ctx.translate(x, rim(x) + 1);
  ctx.rotate(Math.atan(slope(x)));
  ctx.globalCompositeOperation = "lighter";
  ctx.globalAlpha = sin(PI * (t / .54) ** .62) ** 2;
  const light = ctx.createRadialGradient(0, 0, 0, 0, 0, 18);
  light.addColorStop(0, "#effaff");
  light.addColorStop(.25, "#adcfff69");
  light.addColorStop(1, "#7daaff00");
  ctx.fillStyle = light;
  ctx.fillRect(-18, -18, 36, 36);
  const span = min(82 * (1 - exp(-11 * t)), x - 340, 966 - x);
  const bend = span * span * curvature;
  ctx.fillStyle = "#daeaffad";
  ctx.beginPath();
  ctx.moveTo(-span, bend);
  ctx.quadraticCurveTo(0, -bend - 2, span, bend);
  ctx.quadraticCurveTo(0, -bend + 2, -span, bend);
  ctx.fill();
  ctx.restore();
}

export async function createLeaves(art?: HTMLImageElement) {
  const texture = new Image();
  texture.src = new URL("../../assets/fate/leaf.webp", import.meta.url).href;
  await texture.decode();
  const { naturalWidth: w, naturalHeight: h } = texture;
  // Pre-bake into a CPU canvas so the animation loop never crosses GPU/CPU boundaries.
  const sprite = document.createElement("canvas");
  sprite.width = w;
  sprite.height = h;
  sprite.getContext("2d", { willReadFrequently: true })?.drawImage(texture, 0, 0);

  // Shuffle three regions from the tip to the middle, avoiding repeats across groups.
  const regions = [[0, .23], [.38, .62], [.77, 1]];
  let remaining = new Set(regions);
  let previous: number[] | undefined;
  function nextFlight(round: number, canvas: HTMLCanvasElement) {
    if (!remaining.size) remaining = new Set(regions);
    const choices = [...remaining].filter(region => region !== previous);
    previous = choices[Math.floor(Math.random() * choices.length)];
    remaining.delete(previous);
    // The portrait canvas is still detached on its first frame.
    const tip = visibleTip(canvas, art);
    const x = tip + (lastContactX - tip) * between(previous[0], previous[1]);
    return {
      round, x, size: between(48, 56),
      tilt: Math.atan(slope(x)) - PI / 2 + between(-.16, .16),
      swing: between(32, 65) * (Math.random() < .5 ? -1 : 1),
      pace: between(1.65, 2.55), flutter: between(2.7, 3.9),
      phase: between(0, 2 * PI), drift: between(-13, 13),
    };
  }
  let flight: ReturnType<typeof nextFlight>;

  // Project the two sides of the slightly folded leaf around its central vein.
  // The two fragments keep their own part of this same texture after contact.
  function leaf(ctx: Context, length: number, yaw: number, pitch: number, fragment = 0) {
    const scale = length / h;
    const top = fragment > 0 ? h / 2 : 0;
    const height = fragment ? h / 2 : h;
    ctx.scale(scale, scale);
    for (const side of [-1, 1]) {
      const roll = yaw + side * .19;
      const left = side < 0 ? 0 : 47;
      const width = side < 0 ? 48 : w - left;
      ctx.save();
      ctx.transform(cos(roll), sin(pitch) * sin(roll), 0, cos(pitch), 0, 0);
      ctx.globalAlpha *= .76 + .24 * cos(roll - .33);
      ctx.drawImage(sprite, left, top, width, height, left - 47, top - h / 2, width, height);
      ctx.restore();
    }
  }

  function falling(ctx: Context, age: number) {
    // Let the leaf glide broadside onto the edge, then carry the two
    // pieces on with different spin and drag. No outward burst.
    const { x, size, tilt, swing, pace, flutter, phase, drift } = flight;
    const y = rim(x) - size * .19;
    if (age < 0) {
      const t = age;
      const u = clamp(-t / .85);
      const sway = u * u * (3 - 2 * u);
      const dx = swing * (1 - cos(pace * t)) + 27 * sin(flutter * t + phase) * sway + drift * t;
      // At contact the horizontal and vertical speeds match the fragments.
      const dy = 130 * t - 2 * t * t - 45 / flutter * sin(flutter * t);
      const roll = sway * (1.13 * sin(t * 4.02 + phase) + .38 * cos(pace * t));
      ctx.save();
      ctx.translate(x + dx, y + dy);
      ctx.rotate(tilt + sway * (.86 * sin(pace * t + phase) + .32 * cos(4.3 * t)));
      leaf(ctx, size, roll, .48 * sin(flutter * t));
      ctx.restore();
      return;
    }
    const elapsed = max(0, age - .11);
    const part = 1 - exp(-2.2 * elapsed);
    for (const side of [-1, 1]) {
      const spin = (flutter + side * .66) * elapsed;
      const travel = side * (38 * part * part + 17 * elapsed) + 19 * sin(spin) * part + drift * age;
      const drop = 85 * age + 19 * age * age + part * (side * 10 + 7 * sin(spin));
      const ly = y + drop;
      ctx.save();
      if (side < 0 && ly > 510 && ly < 660) ctx.clip(behind, "evenodd");
      ctx.translate(x + travel, ly);
      ctx.rotate(tilt + side * (1.2 * elapsed + .55 * sin(spin)) * part);
      ctx.globalAlpha = clamp((cycle - contact - age) / .65);
      leaf(ctx, size, side * 1.2 * sin(spin) * part, .55 * sin(spin * .73), side);
      ctx.restore();
    }
    reflection(ctx, x, age);
  }

  const distant = [1050, 1500, 536].map((start, i) => ({
    start, period: between(6.9, 8.5), offset: (i + Math.random() * .45) / 3,
    phase: between(0, 2 * PI), swing: between(46, 95),
  }));
  return (ctx: Context, clock: number, wind: number) => {
    const round = Math.floor(clock / cycle);
    if (round !== flight?.round) flight = nextFlight(round, ctx.canvas);
    for (const [i, leafPath] of distant.entries()) {
      const time = wind / leafPath.period + leafPath.offset;
      const p = time % 1;
      // Change direction only between passes, while the leaf is off screen.
      const phase = leafPath.phase + Math.floor(time) * 2.4;
      const ly = p * 1030 - 45;
      ctx.save();
      if (i === 2 && ly > 520 && ly < 640) ctx.clip(behind, "evenodd");
      ctx.translate(leafPath.start + leafPath.swing * sin(12 * p + phase) - 39 * p, ly);
      ctx.rotate(7 * p + sin(16 * p + phase));
      ctx.globalAlpha = .66 - .09 * i;
      leaf(ctx, 20 + 4 * i, 1.22 * cos(18 * p + i), .45 * sin(21 * p));
      ctx.restore();
    }
    falling(ctx, clock % cycle - contact);
  };
}
