import { windTime } from "./leaves";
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
      drawPortrait(t, clock);
      ctx.clearRect(0, 0, w, h);
      const count = Math.min(gold ? 96 : 16, Math.ceil(w / (gold ? 12 : 32)));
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
      ctx.restore();
    },
  };
}
