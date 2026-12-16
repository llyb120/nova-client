// The leaf and the painting share the same 1672 × 941 coordinates, including
// the transparent portrait canvas's object-fit crop.
const { sin, cos, exp, PI, min, max } = Math;
const cycle = 8, contact = 4.6;
const x = 742, y = 570.5, size = 52;
const clamp = (t: number) => max(0, min(1, t));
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

// The far fragment passes behind the painted silver band. The near one remains visible.
const behind = new Path2D("M0 0 H1672 V941 H0Z M293 610 Q309 597 340 592 Q652 553 966 580 L966 595 Q652 568 340 602Z");

// A brief reflection follows the existing curve without covering the leaf.
function reflection(ctx: Context, t: number) {
  if (t < 0 || t >= .54) return;
  ctx.save();
  const shift = -80 * (t / .54) ** 2;
  ctx.translate(x + shift, y + 1 + .016 * shift + .00015 * shift * shift);
  ctx.rotate(.016 + .0003 * shift);
  ctx.globalCompositeOperation = "lighter";
  ctx.globalAlpha = sin(PI * (t / .54) ** .62) ** 2;
  const light = ctx.createRadialGradient(0, 0, 0, 0, 0, 18);
  light.addColorStop(0, "#effaff");
  light.addColorStop(.25, "#adcfff69");
  light.addColorStop(1, "#7daaff00");
  ctx.fillStyle = light;
  ctx.fillRect(-18, -18, 36, 36);
  const span = 82 * (1 - exp(-11 * t));
  const bend = span * span * .00015;
  ctx.fillStyle = "#daeaffad";
  ctx.beginPath();
  ctx.moveTo(-span, bend);
  ctx.quadraticCurveTo(0, -bend - 2, span, bend);
  ctx.quadraticCurveTo(0, -bend + 2, -span, bend);
  ctx.fill();
  ctx.restore();
}

export async function createLeaves() {
  const texture = new Image();
  texture.src = new URL("../../assets/fate/leaf.webp", import.meta.url).href;
  await texture.decode();
  const { naturalWidth: w, naturalHeight: h } = texture;
  // Pre-bake into a CPU canvas so the animation loop never crosses GPU/CPU boundaries.
  const sprite = document.createElement("canvas");
  sprite.width = w;
  sprite.height = h;
  sprite.getContext("2d", { willReadFrequently: true })?.drawImage(texture, 0, 0);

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
    const t = min(0, age);
    const sway = clamp(-t / .85);
    const dx = 52 * (1 - cos(2.13 * t)) + 28 * sin(3.6 * t) * sway + 12 * t;
    const dy = 130 * t - 2 * t * t - 14 * sin(3.25 * t);
    const tilt = .18 - PI / 2 + sway * (.86 * sin(2.44 * t) + .32 * cos(4.3 * t));
    const roll = sway * (1.13 * sin(t * 4.02) + .38 * cos(2.6 * t));
    if (age < 0) {
      ctx.save();
      ctx.translate(x + dx, y - 10 + dy);
      ctx.rotate(tilt);
      leaf(ctx, size, roll, .48 * sin(3 * t));
      ctx.restore();
      return;
    }
    const drift = max(0, age - .11);
    const part = 1 - exp(-2.2 * drift);
    for (const side of [-1, 1]) {
      const flutter = (3.5 + side * .66) * drift;
      const travel = side * (38 * part * part + 17 * drift) + 19 * sin(flutter) * part + 12 * age;
      const drop = 85 * age + 19 * age * age + part * (side * 10 + 7 * sin(flutter));
      const ly = y - 10 + drop;
      ctx.save();
      if (side < 0 && ly > 510 && ly < 660) ctx.clip(behind, "evenodd");
      ctx.translate(x + travel, ly);
      ctx.rotate(tilt + side * (1.2 * drift + .55 * sin(flutter)) * part);
      ctx.globalAlpha = clamp((cycle - contact - age) / .65);
      leaf(ctx, size, side * 1.2 * sin(flutter) * part, .55 * sin(flutter * .73), side);
      ctx.restore();
    }
    reflection(ctx, age);
  }

  return (ctx: Context, clock: number, wind: number) => {
    for (const [i, start] of [1050, 1500, 536].entries()) {
      const p = (wind / 7.6 + i / 3) % 1;
      const ly = p * 1030 - 45;
      ctx.save();
      if (i === 2 && ly > 520 && ly < 640) ctx.clip(behind, "evenodd");
      ctx.translate(start + 74 * sin(12 * p + i) - 39 * p, ly);
      ctx.rotate(7 * p + sin(16 * p + i));
      ctx.globalAlpha = .66 - .09 * i;
      leaf(ctx, 20 + 4 * i, 1.22 * cos(18 * p + i), .45 * sin(21 * p));
      ctx.restore();
    }
    falling(ctx, clock % cycle - contact);
  };
}
