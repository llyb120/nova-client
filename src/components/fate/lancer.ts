import type { Plane } from "./motion";

type Context = CanvasRenderingContext2D;
const { PI, cos, sin, exp, min } = Math;
const fract = (n: number) => n - Math.floor(n);
const pulse = (t: number, center: number, width: number) => exp(-(((t - center) / width) ** 2));

// The painted point is the origin of the weapon. All lengths along the shaft
// and its two bevels are measured on the same straight axis as the rear grip.
const tipX = 218, tipY = 894, angle = -25.906 * PI / 180;
const shaft = new Path2D("M687 -14 L1398 -10 M1479 -9 L1635 -8 M689 14 L907 13 M966 12 L1389 10 M1481 9 L1635 8");
const bevel = new Path2D(
  "M0 0 Q144 -26 270 -35 L394 -46 Q457 -51 485 -71 Q478 -52 449 -41 Q504 -38 548 -54 " +
  "L613 -72 Q574 -50 563 -27 Q605 -17 639 -17 M0 0 Q144 26 270 35 L394 46 " +
  "Q457 51 485 71 Q478 52 449 41 Q504 38 548 54 L613 72 Q574 50 563 27 Q605 17 639 17",
);
const knot = new Path2D(
  "M160 0 Q206 -1 234 -11 Q283 -25 331 0 T428 0 T525 0 Q575 22 622 0 " +
  "M160 0 Q206 1 234 11 Q283 25 331 0 T428 0 T525 0 Q575 -22 622 0",
);
const lightning = new Path2D(
  "M845 435 L821 419 L801 390 L769 378 L716 383 L687 357 L663 361 L642 349 L612 364 " +
  "M681 359 L723 331 L757 320 M1065 0 L1051 52 L1082 92 L1094 149",
);

// One small radial sprite for the moving highlights, no per-frame blur filters.
function corona() {
  const glow = document.createElement("canvas");
  glow.width = glow.height = 128;
  const c = glow.getContext("2d", { willReadFrequently: true })!;
  const gradient = c.createRadialGradient(64, 64, 0, 64, 64, 64);
  gradient.addColorStop(0, "#fff8f3");
  gradient.addColorStop(.09, "#ff9fae");
  gradient.addColorStop(.27, "#ff163bba");
  gradient.addColorStop(.59, "#ff00294d");
  gradient.addColorStop(1, "#fb002100");
  c.fillStyle = gradient;
  c.fillRect(0, 0, 128, 128);
  return glow;
}

export function createSurge(film: HTMLElement, ctx: Context, plane: Plane) {
  const glow = corona();
  function light(x: number, y: number, rx: number, ry: number, alpha: number, angle = 0) {
    ctx.save();
    ctx.translate(x, y);
    ctx.rotate(angle);
    ctx.globalAlpha = min(1, alpha);
    ctx.drawImage(glow, -rx, -ry, rx * 2, ry * 2);
    ctx.restore();
  }

  function energy(path: Path2D, width: number, alpha: number, core: string | CanvasGradient) {
    ctx.globalAlpha = alpha * .18;
    ctx.lineWidth = width * 6;
    ctx.strokeStyle = "#ff002e";
    ctx.stroke(path);
    ctx.globalAlpha = alpha * .5;
    ctx.lineWidth = width * 2.6;
    ctx.strokeStyle = "#ff1039";
    ctx.stroke(path);
    ctx.globalAlpha = alpha;
    ctx.lineWidth = width;
    ctx.strokeStyle = core;
    ctx.stroke(path);
  }

  // Filaments pass over and under the blade. Their ends are pinned to the
  // point and socket, with a wider, turbulent loop at the barbs.
  function arc(t: number, side: number, power: number) {
    const path = new Path2D();
    path.moveTo(0, 0);
    for (let j = 1; j <= 42; j++) {
      const u = j / 42, phase = 14 * u + t * 6 + side;
      const wave = 15 * sin(phase) + 9 * sin(3.4 * phase) + 7 * sin(103 * u - 19 * t);
      const offset = sin(PI * u) * (side * (62 + 38 * power) + wave);
      path.lineTo(u * 688, offset);
    }
    energy(path, 1 + 1.6 * power, .31 + .56 * power, "#ffccd7");
  }

  // Wind pulls the free strands behind the gold tie while the spear stays level.
  function hair(t: number, load: number) {
    for (let i = 0; i < 4; i++) {
      const wave = sin(3.8 * t + i * 1.7) * (14 + 22 * load);
      ctx.beginPath();
      ctx.moveTo(1052, 196);
      ctx.bezierCurveTo(930, 126 - 10 * i, 744, 12 + wave + 41 * i, 605 - 15 * i, 204 + 20 * i + wave);
      ctx.lineWidth = i === 1 ? 2.8 : 1.4;
      ctx.strokeStyle = i % 2 ? "#10163c" : "#838aff";
      ctx.globalAlpha = .69;
      ctx.stroke();
    }
  }

  return (t: number, width: number, height: number) => {
    // Draw in, hold, then a second, shorter heartbeat. Never flash the full frame.
    const beat = t / 3.8;
    const phase = fract(beat);
    const load = (.5 - .5 * cos(2 * PI * phase)) ** 2;
    const kick = pulse(phase, .56, .047) + .58 * pulse(phase, .69, .038);
    const power = .62 * load + .38 * kick;
    const slip = (.001 + kick * .003) * sin(18 * t);
    film.style.transform = `translate(${width * slip}px,${height * (.002 * sin(4 * t) + kick * .004 * cos(32 * t))}px) scale(${1.012 + .026 * load + .006 * kick})`;

    ctx.save();
    ctx.translate(plane.x, plane.y);
    ctx.scale(plane.scale, plane.scale);
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    hair(t, load);
    // Rain travels downwind at different depths. Keep the text column quiet.
    const wind = t + .16 * sin(2 * PI * phase - PI);
    ctx.strokeStyle = "#b0d2ff";
    for (let i = 0; i < 105; i++) {
      const depth = fract(i * .37 + .05), travel = wind * (.63 + depth * .93);
      const y = fract(i * .819 + travel) * 1110 - 85;
      const x = fract(i * .618 - .21 * travel) * 1800;
      const length = (22 + 65 * depth) * (1 + .55 * load);
      ctx.globalAlpha = (x < 560 ? .033 : .08) + depth * .1;
      ctx.lineWidth = .6 + depth * .85;
      ctx.beginPath();
      ctx.moveTo(x, y);
      ctx.lineTo(x - length * .365, y + length);
      ctx.stroke();
    }

    ctx.globalCompositeOperation = "lighter";
    energy(lightning, 1.8, power * (.47 + .37 * sin(27 * t)), "#ffe8eb");
    light(1172, 315, 23, 7, .18 + .62 * kick, .37);
    light(1253, 297, 28, 8, .14 + .72 * kick, -.5);

    ctx.save();
    ctx.translate(tipX, tipY);
    ctx.rotate(angle);
    const flow = ctx.createLinearGradient(0, 0, 1635, 0);
    for (let i = 0; i <= 42; i++) {
      const u = i / 42;
      const heat = (.5 + .5 * cos(2 * PI * (u * 2.6 + 5 * beat))) ** 5;
      flow.addColorStop(u, `rgba(255,221,211,${.12 + .88 * heat})`);
    }
    energy(shaft, 1.6 + power * 1.8, .37 + power * .47, flow);
    energy(knot, 2.4 + power * 2.6, .5 + power * .48, flow);
    energy(bevel, 1.8 + power * 1.8, .53 + power * .43, flow);
    arc(t, -1, power);
    arc(t, 1, power);
    light(1260, 0, 151, 35, .19 + .47 * load);
    light(912, 0, 118, 49, .16 + .31 * load);
    light(660, -19, 62, 30, .28 + .63 * power);
    light(426, 0, 297, 94, .19 + .46 * power);

    // Both pulses arrive at the tip exactly on a heartbeat. The leading
    // edge of the reflection sweeps the ground beneath the blade.
    for (const offset of [.56, .69]) {
      const u = fract(offset - beat) / .42;
      if (u > 1) continue;
      light(1385 * u, 0, 150, 48, sin(PI * u) ** .5);
    }
    ctx.restore();
    light(tipX, tipY, 68 + kick * 113, 52 + kick * 76, .53 + .47 * kick);
    light(tipX, tipY, 133 + kick * 260, 3 + kick * 8, .49 + kick * .5, -.1);
    light(tipX + 540 * (1 - load), 915 - 58 * (1 - load), 230, 16, .21 + .55 * power, -.11);

    // Project fragments from the pressure front towards the camera. Trail
    // lengths increase with proximity, rather than spawning screen-wide lines.
    for (let i = 0; i < 76; i++) {
      const a = i * 2.4, age = fract(i * .379 + wind * (.34 + .42 * fract(i * .716)));
      const depth = 1.18 - age, reach = 1 / depth;
      const dx = 60 + cos(a) * (190 + 135 * fract(i * .794));
      const dy = sin(a) * 166;
      const x = 1020 + dx * reach - 247 * age;
      const y = 618 + dy * reach + 119 * age * age;
      if (x < 400 || y < 0 || x > 1700 || y > 941) continue;
      ctx.save();
      ctx.translate(x, y);
      ctx.globalAlpha = min(1, 4 * age, 6 * (1 - age), (x - 400) / 360);
      if (i % 7 === 0) {
        ctx.globalCompositeOperation = "source-over";
        ctx.rotate(a + t * (1.5 + sin(i)));
        ctx.scale(reach, reach);
        ctx.fillStyle = "#0a0e20";
        ctx.beginPath();
        ctx.moveTo(-5, 0);
        ctx.lineTo(0, -3);
        ctx.lineTo(6, 1);
        ctx.lineTo(-2, 3);
        ctx.fill();
        ctx.fillStyle = "#db3d58";
        ctx.fillRect(-3, 1, 7, .7);
      } else {
        ctx.rotate(Math.atan2(dy, dx - 247 * depth * depth));
        const tail = (3 + 10 * power) * reach * reach;
        ctx.fillStyle = i % 4 ? "#ff264b" : "#ffb4ba";
        ctx.beginPath();
        ctx.moveTo(-tail, 0);
        ctx.lineTo(0, -reach);
        ctx.lineTo(reach * 2, 0);
        ctx.lineTo(0, reach);
        ctx.fill();
      }
      ctx.restore();
    }
    ctx.restore();
  };
}
