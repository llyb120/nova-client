import { portrait } from "./portrait";
import type { Painter } from "./motion";

type Context = CanvasRenderingContext2D;
const tau = 2 * Math.PI;
const fraction = (value: number) => value - Math.floor(value);

function glint(ctx: Context, x: number, y: number, radius: number, color: string) {
  ctx.save();
  ctx.translate(x, y);
  ctx.scale(radius, radius);
  ctx.fillStyle = color;
  ctx.beginPath();
  ctx.moveTo(0, -1.4);
  ctx.quadraticCurveTo(.035, -.04, 1, 0);
  ctx.quadraticCurveTo(.035, .04, 0, 1.4);
  ctx.quadraticCurveTo(-.035, .04, -1, 0);
  ctx.quadraticCurveTo(-.035, -.04, 0, -1.4);
  ctx.fill();
  ctx.restore();
}

// Engrave once, then turn the two rings at different speeds around the title.
function sunDial() {
  const rays = new Path2D(), rim = new Path2D();
  rim.arc(0, 0, 1, 0, tau);
  rim.moveTo(.98, 0);
  rim.arc(0, 0, .98, 0, tau);
  for (let i = 0; i < 120; i++) {
    const a = tau * i / 120, x = Math.cos(a), y = Math.sin(a);
    const length = i % 10 === 0 ? 1.12 : i % 5 === 0 ? 1.06 : 1.028;
    rays.moveTo(x, y);
    rays.lineTo(x * length, y * length);
    if (i % 10 === 0) {
      for (const sign of [-1, 1]) {
        rim.moveTo(.91 * x, .91 * y);
        rim.lineTo(x * .975 + sign * .041 * y, y * .975 - sign * .041 * x);
        rim.lineTo(x * .995, y * .995);
      }
    }
  }
  return (ctx: Context, t: number, x: number, y: number, r: number) => {
    if (!r) return;
    ctx.save();
    ctx.translate(x, y);
    ctx.scale(r, r);
    ctx.lineWidth = .85 / r;
    ctx.strokeStyle = "#ffcf73";
    ctx.globalAlpha = .24;
    ctx.rotate(-t * .037);
    ctx.stroke(rim);
    ctx.rotate(t * .096);
    ctx.globalAlpha = .42;
    ctx.stroke(rays);
    for (let i = 0; i < 12; i++) {
      ctx.rotate(tau / 12);
      ctx.globalAlpha = .35 + .55 * Math.pow(Math.cos(2 * t + i), 6);
      glint(ctx, 1, 0, .032, "#fff0a2");
    }
    ctx.restore();
  };
}

// All three crescents cross the same point at the same instant. The bright
// edge lasts a fraction of a second, leaving a much slower silver afterimage.
function swallow(ctx: Context, t: number, w: number, h: number) {
  const phase = t % 8;
  if (phase > 2.32) return;
  const focus = Math.min(w, h * 1.7);
  ctx.save();
  ctx.translate(w * .47, h * .51);
  if (phase < .58) {
    ctx.globalAlpha = phase / .58;
    glint(ctx, 0, 0, 2 + phase * 12, "#e1e5ff");
  } else {
    const elapsed = phase - .58;
    const reach = 1 - Math.pow(1 - Math.min(1, elapsed / .16), 3);
    const fade = Math.pow(1 - elapsed / 1.74, 2);
    ctx.globalAlpha = fade;
    ctx.shadowColor = "#807bff";
    ctx.shadowBlur = 10;
    const length = reach * focus * .205;
    for (const angle of [-.27, .92, -1.22]) {
      ctx.save();
      ctx.rotate(angle);
      const bend = length * .2, thickness = (1.3 + 4 * fade) * focus / 1000;
      const edge = ctx.createLinearGradient(-length, 0, length, 0);
      edge.addColorStop(0, "#837aff00");
      edge.addColorStop(.18, "#a9caff");
      edge.addColorStop(.48, "#ffffff");
      edge.addColorStop(.75, "#ddcaff");
      edge.addColorStop(1, "#9a89ff00");
      ctx.fillStyle = edge;
      for (const width of [thickness, thickness * .25]) {
        ctx.beginPath();
        ctx.moveTo(-length, bend);
        ctx.quadraticCurveTo(0, -bend - width, length, bend);
        ctx.quadraticCurveTo(0, -bend + width, -length, bend);
        ctx.fill();
        ctx.translate(0, 2 * thickness);
        ctx.globalAlpha = fade * .55;
      }
      ctx.restore();
    }
    ctx.globalCompositeOperation = "lighter";
    const r = focus * .085;
    const glow = ctx.createRadialGradient(0, 0, 0, 0, 0, r);
    glow.addColorStop(0, "#effaff");
    glow.addColorStop(.17, "#789fff70");
    glow.addColorStop(1, "#444dff00");
    ctx.shadowBlur = 0;
    ctx.fillStyle = glow;
    ctx.fillRect(-r, -r, 2 * r, 2 * r);
    glint(ctx, 0, 0, focus * (.004 + .012 * fade), "#fff");
  }
  ctx.restore();
}

// Hold the air and the cloth for the instant before the three cuts, then
// continue from the same pose. Integrate the eased speed to avoid a time jump.
export function windTime(t: number) {
  const phase = t % 8;
  const start = Math.floor(t / 8) * 7.31;
  if (phase < .15) return start + phase - phase * phase / .3;
  if (phase < .64) return start + .075;
  if (phase < .89) return start + .075 + (phase - .64) ** 2 / .5;
  return start + phase - .69;
}

export function ornament(
  ctx: Context, scene: "gilgamesh" | "assassin", poem: HTMLElement, art: HTMLImageElement, signal: AbortSignal,
): Painter {
  const drawPortrait = portrait(art, scene, signal);
  const gold = scene === "gilgamesh";
  const dial = gold ? sunDial() : null;
  let cx = 0, cy = 0, radius = 0;
  return {
    layout() {
      if (!dial) return;
      const padding = parseFloat(getComputedStyle(poem).paddingTop);
      cx = poem.offsetLeft + poem.offsetWidth / 2;
      cy = poem.offsetTop + (poem.offsetHeight + padding) / 2;
      radius = .44 * Math.min(poem.offsetWidth, poem.offsetHeight - padding);
    },
    paint(clock, w, h) {
      const t = gold ? clock : windTime(clock);
      drawPortrait(t);
      ctx.clearRect(0, 0, w, h);
      const count = Math.min(gold ? 96 : 35, Math.ceil(w / (gold ? 12 : 32)));
      ctx.save();
      for (let i = 0; i < count; i++) {
        const seed = fraction(i * .61803), depth = .25 + fraction(i * .421);
        const a = t * depth + i * 13;
        const life = fraction(i * .379 + t * .066 * depth);
        const x = w * fraction(seed + .03 * Math.sin(a) - (gold ? 0 : t * .024 * depth));
        const y = (gold ? 1 - life : life) * h;
        ctx.save();
        ctx.globalAlpha = Math.sin(life * Math.PI) * (.6 + .32 * Math.cos(a * 2));
        if (gold && i % 6 === 0) {
          glint(ctx, x, y, 7 * depth, "#fff2b0");
        } else {
          ctx.translate(x, y);
          ctx.rotate(a * 1.6);
          ctx.scale(depth, depth * Math.cos(a));
          if (gold) {
            ctx.fillStyle = i % 2 ? "#ffc549" : "#fff0b0";
            ctx.fillRect(-1.7, -2.6, 3.4, 5.2);
          } else {
            ctx.fillStyle = i % 2 ? "#ffdbf5" : "#e1ceff";
            ctx.beginPath();
            ctx.moveTo(-7, 0);
            ctx.quadraticCurveTo(1, -7, 7, -1);
            ctx.lineTo(4, 0);
            ctx.quadraticCurveTo(8, 4, -7, 0);
            ctx.fill();
          }
        }
        ctx.restore();
      }
      if (dial) dial(ctx, t, cx, cy, radius);
      else swallow(ctx, clock, w, h);
      ctx.restore();
    },
  };
}
