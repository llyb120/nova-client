// All coordinates belong to the 1672 × 941 painting. Drawing on its portrait
// layer keeps the point of contact fixed across window sizes and object-fit crops.
const { sin, cos, exp, min, max } = Math;
const cycle = 8, contact = 4.6;
const x = 780, y = 513.5, slope = Math.atan(.27);
const clamp = (t: number) => max(0, min(1, t));

// The wind subsides just before the leaf lands. Gravity keeps its own clock.
// Integrate the eased speed so the hair, sleeves and petals resume smoothly.
export function windTime(t: number) {
  const phase = t % cycle - contact + .58;
  const start = t - phase - Math.floor(t / cycle) * .69;
  if (phase < 0) return start + phase;
  if (phase < .15) return start + phase - phase * phase / .3;
  if (phase < .64) return start + .075;
  if (phase < .89) return start + .075 + (phase - .64) ** 2 / .5;
  return start + phase - .69;
}

type Context = CanvasRenderingContext2D;

// A single silhouette with a shared midrib. Only the left half carries the stem.
const half = new Path2D(
  "M0 -11 Q8 -18 23 -20 L18 -16 L20 -15 Q16 -12 9 -9 Q20 -11 36 -4 L28 -3 L30 -1 L21 0 L23 2 L11 1 " +
  "Q20 8 27 25 L20 20 L21 23 L13 16 L13 19 L6 9 L7 18 L5 17 Q5 24 0 34Z");
const veins = new Path2D("M0 -10 L18 -18 M0 -10 Q14 -4 29 -4 M0 -10 Q11 3 23 20 M0 -10 L0 32 M0 8 L5 14 M9 1 L15 5");
const stem = new Path2D("M0 -9 Q4 -22 0 -32");
// The far half disappears behind the silver band, the near half passes in front.
const behind = new Path2D("M0 0 H1672 V941 H0Z M447 414 Q723 506 1015 572 L1015 587 Q723 517 447 414Z");

function leaf(ctx: Context, side: number) {
  ctx.save();
  ctx.scale(side, 1);
  ctx.strokeStyle = "#ffd683";
  if (side < 0) {
    ctx.lineWidth = 1.35;
    ctx.stroke(stem);
  }
  const fill = ctx.createLinearGradient(0, -20, 15, 31);
  fill.addColorStop(0, side < 0 ? "#ffac4b" : "#ffdc88");
  fill.addColorStop(.48, side < 0 ? "#cf362b" : "#f75a28");
  fill.addColorStop(1, side < 0 ? "#9c1730" : "#cc1e32");
  ctx.fillStyle = fill;
  ctx.fill(half);
  ctx.lineWidth = .7;
  ctx.stroke(half);
  ctx.strokeStyle = "#ffe18caa";
  ctx.stroke(veins);
  ctx.restore();
}

// Three simultaneous, tapered silver reflections echo 燕返 at the contact point.
function flash(ctx: Context, age: number) {
  if (age < 0 || age >= .65) return;
  const reach = 1 - (1 - clamp(age / .17)) ** 3;
  ctx.save();
  ctx.translate(x, y);
  ctx.globalCompositeOperation = "lighter";
  ctx.globalAlpha = (1 - age / .65) ** 2;
  const halo = ctx.createRadialGradient(0, 0, 0, 0, 0, 48);
  halo.addColorStop(0, "#f3ffff");
  halo.addColorStop(.17, "#8ccfff98");
  halo.addColorStop(1, "#5957ef00");
  ctx.fillStyle = halo;
  ctx.fillRect(-48, -48, 96, 96);
  ctx.fillStyle = "#bcd7ff";
  for (const a of [slope, -.57, 1.19]) {
    const along = a === slope;
    const length = (along ? 230 : 104) * reach, bend = along ? -9 : 10;
    ctx.save();
    ctx.rotate(a);
    ctx.beginPath();
    ctx.moveTo(-length, bend);
    ctx.quadraticCurveTo(0, -bend - 3, length, bend);
    ctx.quadraticCurveTo(0, -bend + 3, -length, bend);
    ctx.fill();
    ctx.restore();
  }
  ctx.restore();
}

function falling(ctx: Context, age: number) {
  // Approach with diminishing sway. At age 0 the lowest tip (0,34)
  // touches (x,y) exactly. Both halves start at that same pose.
  const t = min(0, age);
  const sway = clamp(-t / 1.25);
  const cx = x + 34 * sin(slope) + sway * (77 * sin(3.1 * t) + 46 * sin(1.27 * t));
  const cy = y - 34 * cos(slope) + 110 * t - 3 * t * t + 22 * sin(2.4 * t);
  const angle = slope + sway * (.72 * sin(3.45 * t) + .31 * cos(2 * t));
  const roll = .98 * sway * sin(4.6 * t);
  const elapsed = max(0, age);
  // Open at the tip first. The two sides pivot about the base of the stem
  // before separating, then turn independently as the breeze catches them.
  const release = max(0, age - .12);
  const open = 1 - exp(-2.9 * release);
  for (const side of [-1, 1]) {
    ctx.save();
    if (side < 0 && age > 0) ctx.clip(behind, "evenodd");
    const flutter = release * (3.2 + side * .66);
    const dx = side * (83 * open * open + 22 * release) + 23 * sin(flutter) * open;
    const dy = elapsed * (122 + 12 * side + 12 * elapsed) + 10 * sin(flutter) * open;
    ctx.translate(cx + dx, cy + dy);
    ctx.rotate(angle);
    ctx.translate(0, -10);
    ctx.rotate(-side * (.35 * (1 - exp(-8 * elapsed)) + 1.03 * release) + .37 * sin(flutter) * open);
    ctx.scale(cos(roll + 1.26 * sin(flutter) * open), 1);
    ctx.translate(0, 10);
    ctx.globalAlpha = clamp((cycle - contact - elapsed) / .7);
    leaf(ctx, side);
    ctx.restore();
  }
  flash(ctx, age);
}

export function maples(ctx: Context, clock: number, wind: number) {
  // Stagger the quieter leaves in the distance, away from the silver edge.
  for (const [i, start] of [1030, 1500, 550].entries()) {
    const p = (wind / 7.6 + i / 3) % 1;
    const size = .34 + i * .06;
    ctx.save();
    if (i === 2) ctx.clip(behind, "evenodd");
    ctx.translate(start + 83 * sin(12 * p + i) - 39 * p, p * 1030 - 45);
    ctx.rotate(8 * p + sin(17 * p + i));
    ctx.scale(size * cos(14 * p + i), size);
    ctx.globalAlpha = .66 - .12 * i;
    leaf(ctx, -1);
    leaf(ctx, 1);
    ctx.restore();
  }
  falling(ctx, clock % cycle - contact);
}
