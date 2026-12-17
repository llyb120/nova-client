import type { Plane } from "./motion";

type Context = CanvasRenderingContext2D;
const { PI, sin, exp, min, max } = Math;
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

const cycle = 8.4;
function smooth(t: number, from: number, to: number) {
  const x = min(1, max(0, (t - from) / (to - from)));
  return x * x * (3 - 2 * x);
}

// A small tile of repeatable, smoothly interpolated noise.
const grain = Float32Array.from({ length: 4096 }, (_, i) => fract(sin(i * 12.9898) * 43758.5453) - .5);
function noise(x: number, y: number) {
  const i = Math.floor(x), j = Math.floor(y);
  const left = i & 63, right = (i + 1) & 63, top = (j & 63) * 64, bottom = ((j + 1) & 63) * 64;
  const u = x - i, v = y - j;
  const a = u * u * (3 - 2 * u), b = v * v * (3 - 2 * v);
  const lo = grain[top + left] * (1 - a) + grain[top + right] * a;
  const hi = grain[bottom + left] * (1 - a) + grain[bottom + right] * a;
  return lo + (hi - lo) * b;
}

// The strip follows the weapon at a fixed resolution, even on high-DPI displays.
function createFlame() {
  const strip = document.createElement("canvas");
  const w = strip.width = 700, h = strip.height = 160;
  const step = 1680 / w, axis = 100;
  const c = strip.getContext("2d", { willReadFrequently: true })!;
  const pixels = c.createImageData(w, h);
  const data = pixels.data;
  // Integrate the light of each 48px section for reflections on steel and water.
  const radiance = new Float32Array(w / 20);
  const columns = Array.from({ length: w }, (_, i) => {
    const x = step * (i + .5);
    const radius = x < 650 ? min(x * .132, 46, 17 + (650 - x) * .24) : 17 - .008 * (x - 650);
    const size = (76 + 60 * smooth(x, 820, 430)) * (.18 + .82 * smooth(x, 0, 300));
    const grip = smooth(x, 0, 68) * smooth(x, 1650, 1590) * smooth(Math.abs(x - 1438), 28, 73);
    // Allow for the chin, the open hand and the rear fist.
    const upper = size * (.6 + .4 * smooth(x, 175, 410)) * (1 - .96 * pulse(x, 1117, 130));
    const lower = size * .57 * (1 - .91 * pulse(x, 931, 95));
    return { x, radius, upper, lower, grip, palm: grip * smooth(Math.abs(x - 933), 16, 50) };
  });

  return (ctx: Context, seconds: number, strength: number) => {
    const amplitude = .89 + .39 * strength;
    data.fill(0);
    radiance.fill(0);
    for (let i = 0; i < w; i++) {
      const { x, radius, upper, lower, grip, palm } = columns[i];
      if (!grip) continue;
      const fuel = noise(x / 109, seconds * 1.6);
      const start = max(0, Math.floor(axis - (radius + amplitude * upper * 1.44) / step));
      const end = min(h, Math.ceil(axis + (radius + amplitude * lower * 1.44) / step));
      let light = 0;
      for (let j = start; j < end; j++) {
        const y = step * (j + .5 - axis);
        const d = Math.abs(y) - radius;
        const span = amplitude * (y < 0 ? upper : lower);
        if (d < -4) continue;

        // Buoyancy carries the upper flames up and away from the blade.
        // Below, the same flow trails along the underside of the spear.
        const u = y < 0 ? x - .8 * d : x - d * (1.03 + .012 * d);
        const lift = d / (1 + d * .0022);
        const v = y < 0 ? lift - seconds * 142 : 1.6 * lift - seconds * 145 + 1900;
        const roll = noise(u / 76 + .25 * seconds, v / 54 + .43 * seconds);
        const eddy = noise(u / 22 + 1.5 * roll, v / 28 - seconds * .64);
        const flow = u + (roll * 69 + eddy * 25) * min(1, .29 + d / 41);
        const flame = noise(flow / 37, v / 88 - roll * .39 + eddy * .28);
        const wisp = noise(flow / 15 + flame * 1.5, v / 47 + eddy * .72);
        const fleck = noise(flow / 7 + wisp * 1.5, v / 14);
        const heat = .53 - d / span + .25 * fuel + .24 * roll +
          (1.02 * flame + .48 * wisp + .27 * fleck) * min(1, .62 + d / 22);
        if (heat < -.33 && d > 42) continue;

        const hot = smooth(heat, .34, .91);
        const edge = smooth(d, -4, 4) * (y < 0 ? grip : palm * .78) * smooth(d, span * 1.44, span);
        light += edge * hot;
        const k = (j * w + i) * 4;
        data[k] = 255;
        data[k + 1] = 4 + 152 * hot;
        data[k + 2] = 26 + 66 * hot * hot;
        const glow = 32 * smooth(d, 43, 0) + 38 * smooth(heat, -.33, .27);
        data[k + 3] = edge * (glow + 85 * smooth(heat, .05, .3) + 86 * hot);
      }
      radiance[Math.floor(i / 20)] += light / 240;
    }
    c.putImageData(pixels, 0, 0);
    ctx.drawImage(strip, 0, -axis * step, w * step, h * step);
    return radiance;
  };
}

// Integrate the deceleration and release so each drop resumes where it stopped.
function rainTime(seconds: number, t: number) {
  const ramp = (u: number, length: number) => u <= 0 ? 0 : u < length ? u * u / (2 * length) : u - length / 2;
  const pause = (4.14 + 4.58) / 2 - (.88 + 1.58) / 2;
  return seconds - Math.floor(seconds / cycle) * pause - ramp(t - .88, .7) + ramp(t - 4.14, .44);
}

// Reusable radial sprites avoid per-frame blur filters.
function corona(red: boolean) {
  const glow = document.createElement("canvas");
  glow.width = glow.height = 128;
  const c = glow.getContext("2d", { willReadFrequently: true })!;
  const gradient = c.createRadialGradient(64, 64, 0, 64, 64, 64);
  gradient.addColorStop(0, red ? "#ff0a2e" : "#fff8f3");
  gradient.addColorStop(.09, red ? "#ff0126d0" : "#ff9fae");
  gradient.addColorStop(.27, "#ff163bba");
  gradient.addColorStop(.59, "#ff00294d");
  gradient.addColorStop(1, "#fb002100");
  c.fillStyle = gradient;
  c.fillRect(0, 0, 128, 128);
  return glow;
}

export async function createSurge(ctx: Context, plane: Plane, intro: boolean) {
  // The wide shot is always present. A failed insert must never blank it.
  const gaze = new Image();
  if (intro) {
    gaze.src = new URL("../../assets/fate/lancer-gaze.webp", import.meta.url).href;
    await gaze.decode().catch(() => {});
  }
  const glow = corona(false), halo = corona(true);
  const flame = createFlame();
  function light(x: number, y: number, rx: number, ry: number, alpha: number, angle = 0, sprite = glow) {
    ctx.save();
    ctx.translate(x, y);
    ctx.rotate(angle);
    ctx.globalAlpha = min(1, alpha);
    ctx.drawImage(sprite, -rx, -ry, rx * 2, ry * 2);
    ctx.restore();
  }

  function energy(path: Path2D, width: number, alpha: number, core: string | CanvasGradient) {
    ctx.globalAlpha = alpha * .085;
    ctx.lineWidth = width * 6;
    ctx.strokeStyle = "#ff002e";
    ctx.stroke(path);
    ctx.globalAlpha = alpha * .32;
    ctx.lineWidth = width * 2.6;
    ctx.strokeStyle = "#ff1039";
    ctx.stroke(path);
    ctx.globalAlpha = alpha;
    ctx.lineWidth = width;
    ctx.strokeStyle = core;
    ctx.stroke(path);
  }

  // The eyes are a separate shot, cut along the line of the brow. Keep the
  // weapon in the lower part of the frame, even at maximum aperture.
  function closeup(t: number, open: number) {
    const focus = smooth(t, .68, 1.96);
    const lock = smooth(t, 1.43, 1.54);
    const catchlight = pulse(t, 1.57, .13);
    const zoom = .648 + .042 * focus + .022 * lock;
    ctx.save();
    ctx.translate(1068 - 30 * focus, 310 + 9 * focus);
    ctx.scale(zoom, zoom);
    const aperture = new Path2D();
    aperture.moveTo(-1086, 127 - 128 * open);
    aperture.lineTo(1086, -127 - 209 * open);
    aperture.lineTo(1086, -127 + 203 * open);
    aperture.lineTo(-1086, 127 + 149 * open);
    ctx.save();
    ctx.clip(aperture);
    ctx.drawImage(gaze, -1086, -391, 2172, 724);
    // The pupils contract before the cut back to the point.
    for (const [x, y, skew] of [[-577, 72, .25], [580, -64, -.41]]) {
      ctx.save();
      ctx.translate(x, y);
      ctx.rotate(skew);
      ctx.beginPath();
      ctx.rect(-126, -20, 252, 117);
      ctx.clip();
      ctx.fillStyle = "#140108";
      ctx.beginPath();
      ctx.arc(0, 0, 38 - 16 * lock, 0, 2 * PI);
      ctx.fill();
      ctx.globalCompositeOperation = "lighter";
      light(0, 56, 154, 52, .19 + .34 * lock + .38 * catchlight);
      light(-73 + 124 * lock, 25, 19 + 145 * catchlight, 7, .4 + .55 * catchlight);
      ctx.restore();
    }
    const fade = ctx.createLinearGradient(-1086, 0, -550, 0);
    fade.addColorStop(0, "#050818");
    fade.addColorStop(1, "#06091900");
    ctx.fillStyle = fade;
    ctx.fillRect(-1086, -391, 536, 724);
    ctx.restore();
    const edge = ctx.createLinearGradient(-1086, 0, 1010, 0);
    edge.addColorStop(0, "#ff023800");
    edge.addColorStop(.38, "#ff174b");
    edge.addColorStop(.79, "#ffd3db");
    edge.addColorStop(1, "#ff082e");
    energy(aperture, 1.6, .22 + .76 * (1 - open), edge);
    ctx.restore();
  }

  // During the hold the rain loses its motion blur and resolves into drops.
  function rain(time: number, still: number) {
    ctx.strokeStyle = "#c6dbff";
    for (let i = 0; i < 94; i++) {
      const depth = fract(i * .371);
      const travel = time * (.56 + depth * .95);
      const y = fract(i * .819 + travel) * 1080 - 80;
      const x = fract(i * .618 - .132 * travel) * 1780;
      const length = 2 + depth * 3 + (19 + 58 * depth) * (1 - still);
      ctx.globalAlpha = (x < 480 ? .02 : .085) + depth * (.11 + .22 * still);
      ctx.lineWidth = .5 + depth * (.8 + 1.7 * still);
      ctx.beginPath();
      ctx.moveTo(x, y);
      ctx.lineTo(x - length * .217, y + length);
      ctx.stroke();
    }
    ctx.globalAlpha = 1;
  }

  // Embers lift out of the long flames on the blade. Change the ignition
  // point each time and let the last of the heat fade before recycling.
  function embers(seconds: number, strength: number) {
    ctx.strokeStyle = "#ff9059";
    for (let i = 0; i < 23; i++) {
      const life = seconds * (.72 + fract(i * .743) * .82) + i * .618;
      const age = fract(life);
      const seed = grain[(i * 119 + Math.floor(life)) & 4095];
      const lift = age * (100 + strength * 45 + 70 * seed);
      const sway = sin(life * 6 + i) * 13 * age;
      const x = 553 + seed * 582 + lift * .75 + sway;
      const y = -57 - lift;
      const alpha = smooth(age, 0, .24) * smooth(age, 1, .26) * (.48 + .32 * strength);
      light(x, y, 6, 7, alpha * .55, 0, halo);
      ctx.globalAlpha = alpha;
      ctx.lineWidth = 1 + fract(i * .39) * 1.45;
      ctx.beginPath();
      ctx.moveTo(x, y);
      ctx.lineTo(x - 2 - sway * .21, y + 3 + seed * 4);
      ctx.stroke();
    }
    ctx.globalAlpha = 1;
  }

  function charge(seconds: number, strength: number, strike: number) {
    ctx.save();
    ctx.translate(tipX, tipY);
    ctx.rotate(angle);
    ctx.globalCompositeOperation = "lighter";
    const heat = flame(ctx, seconds, strength);
    embers(seconds, strength);

    const flow = ctx.createLinearGradient(0, 0, 1680, 0);
    for (let i = 0; i < heat.length; i++) {
      const glint = smooth(heat[i], .06, .99);
      flow.addColorStop((i + .5) / heat.length, `rgba(255,216,181,${.14 + .75 * glint})`);
    }
    energy(shaft, 1.7 + strength, .65 + .24 * strength, flow);
    energy(knot, 2.1 + strength, .42 + .35 * strength, flow);
    energy(bevel, 1.8 + strength, .67 + .26 * strength, flow);
    const flare = min(1, (heat[6] + heat[8] + heat[10]) / 2.7);
    light(660, -19, 68, 31, .2 + .31 * strength + .22 * heat[13]);
    light(392, 0, 471, 170, .24 + .16 * strength + .18 * flare, 0, halo);
    light(1095, 0, 658, 86, .24 + .14 * strength, 0, halo);
    ctx.restore();

    ctx.globalCompositeOperation = "lighter";
    light(tipX, tipY, 53 + strike * 82, 47 + strike * 67, .44 + .51 * strike);
    light(tipX, tipY, 74 + strike * 116, 2 + strike * 3, .29 + .51 * strike, -.097);
    light(tipX + 75, 914, 222, 15, .2 + .44 * strike, -.1);
    light(693, 844, 428, 37, .12 + .25 * strength + .36 * flare, -.118, halo);
    light(563, 860, 153, 6, .08 + .31 * flare, -.1);
    light(1033, 526, 104, 52, .13 + .18 * strength, -.37, halo);
    light(1202, 370, 92, 52, .09 + .14 * strength, -.42, halo);
  }

  return (seconds: number) => {
    const t = seconds % cycle;
    const insert = gaze.naturalWidth ? smooth(seconds, .52, .75) * smooth(seconds, 2.16, 1.99) : 0;
    const lock = smooth(t, .34, 1.55) * smooth(t, 5.32, 4.1);
    const still = smooth(t, .88, 1.58) * smooth(t, 4.58, 4.14);
    const pinch = smooth(t, 3.14, 3.72) * smooth(t, 4.61, 4.21);
    const strike = smooth(t, 3.59, 3.79) * smooth(t, 4.79, 4.25);
    const strength = smooth(t, 1.88, 3.43) * smooth(t, 5.66, 4.3);
    const time = rainTime(seconds, t);
    ctx.save();
    ctx.translate(plane.x, plane.y);
    ctx.scale(plane.scale, plane.scale);
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    if (lock) {
      const shade = ctx.createLinearGradient(20, 0, 820, 0);
      shade.addColorStop(0, "#03061a00");
      shade.addColorStop(1, "#020614");
      ctx.fillStyle = shade;
      ctx.globalAlpha = .37 * lock + .53 * insert;
      ctx.fillRect(0, -plane.y / plane.scale, 1672, plane.h / plane.scale + 2 * plane.y / plane.scale);
      ctx.globalAlpha = 1;
    }
    ctx.save();
    charge(seconds, strength, strike);
    ctx.restore();
    if (insert) closeup(t, insert);
    rain(time, still);
    if (!insert) {
      const glint = pulse(t, 2.28, .14) + .32 * pinch;
      ctx.globalCompositeOperation = "lighter";
      light(1172, 314, 16 + 50 * glint, 6, .18 + .32 * lock + .47 * glint, .29);
      light(1252, 300, 20 + 71 * glint, 7, .21 + .31 * lock + .48 * glint, -.37);
    }
    ctx.restore();
  };
}
