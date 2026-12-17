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

// Work in a narrow strip around the spear. The field and all its buffers
// stay the same size on a Retina / 4K display as in a small window.
function createAura() {
  const strip = document.createElement("canvas");
  const w = strip.width = 560, h = strip.height = 144;
  const c = strip.getContext("2d", { willReadFrequently: true })!;
  const pixels = c.createImageData(w, h);
  const data = pixels.data;
  const columns = Array.from({ length: w }, (_, i) => {
    const x = 3 * (i + .5);
    const radius = x < 650 ? min(x * .132, 46, 17 + (650 - x) * .24) : 17 - .008 * (x - 650);
    // The outer plume clears the chin, the open hand and the rear fist.
    const size = (75 + 39 * smooth(x, 820, 430)) * (.1 + .9 * smooth(x, 0, 285));
    const grip = smooth(x, 0, 68) * smooth(x, 1650, 1590) * smooth(Math.abs(x - 1438), 28, 73);
    const upper = size * (.55 + .45 * smooth(x, 180, 415)) * (1 - .96 * pulse(x, 1117, 130));
    const lower = size * .85 * (1 - .91 * pulse(x, 931, 95));
    return { x, radius, upper, lower, grip, palm: grip * smooth(Math.abs(x - 933), 16, 50) };
  });

  return (ctx: Context, seconds: number, strength: number) => {
    const amplitude = .95 + .47 * strength + .055 * sin(5.2 * seconds);
    data.fill(0);
    for (let i = 0; i < w; i++) {
      const { x, radius, upper, lower, grip, palm } = columns[i];
      if (!grip) continue;
      for (let j = 0; j < h; j++) {
        const y = (j + .5 - h / 2) * 3;
        const d = Math.abs(y) - radius;
        const span = amplitude * (y < 0 ? upper : lower);
        if (d < -4 || d > span * 1.6) continue;
        // Two streams leave the metal, curl back along the shaft, then thin
        // into sharp tongues. The rain can stop without freezing the aura.
        const u = (x - .56 * d) / 41 + 2.32 * seconds + (y < 0 ? 0 : 30);
        const v = d / 88 - 1.82 * seconds;
        const curl = noise(u * .52, v * .84);
        const body = noise(u + curl * 1.84, v + curl * .46);
        const fringe = noise(2.7 * u + curl * 3 + body * 1.6, v * 2.05);
        const density = .55 - d / span + (.37 * curl + 1.02 * body + .57 * fringe) * min(1, .29 + d / 24);
        if (density < -.3) continue;
        const core = smooth(density, .48, .88);
        const rim = smooth(Math.abs(density - .24), .16, 0) * smooth(curl + .4 * fringe, -.44, .16);
        const mask = smooth(d, -4, 5) * (y < 0 ? grip : palm);
        const k = (j * w + i) * 4;
        data[k] = 255;
        data[k + 1] = 2 + 65 * core + 64 * rim;
        data[k + 2] = 36 + 66 * core + 36 * rim;
        data[k + 3] = mask * (35 * smooth(density, -.3, .15) + 60 * smooth(density, 0, .24)
          + 58 * core + 62 * rim);
      }
    }
    c.putImageData(pixels, 0, 0);
    ctx.drawImage(strip, 0, -216, 1680, 432);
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
  const aura = createAura();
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

  function charge(seconds: number, strength: number, strike: number) {
    ctx.save();
    ctx.translate(tipX, tipY);
    ctx.rotate(angle);
    ctx.globalCompositeOperation = "lighter";
    aura(ctx, seconds, strength);

    // Preserve the facets of the blade under the corona. Ripples of light
    // follow the metal on both sides of the two hands, all the way to the butt.
    const flow = ctx.createLinearGradient(0, 0, 1640, 0);
    for (let i = 0; i <= 32; i++) {
      const heat = (.5 + .5 * sin(i * .73 + 6 * seconds)) ** 3;
      flow.addColorStop(i / 32, `rgba(255,224,210,${.18 + heat * .7})`);
    }
    energy(shaft, 1.7 + strength, .65 + .24 * strength, flow);
    energy(knot, 2.1 + strength, .42 + .35 * strength, flow);
    energy(bevel, 1.8 + strength, .67 + .26 * strength, flow);
    light(660, -19, 68, 31, .3 + .4 * strength);
    light(392, 0, 471, 170, .38 + .23 * strength, 0, halo);
    light(1095, 0, 658, 86, .29 + .18 * strength, 0, halo);
    ctx.restore();

    ctx.globalCompositeOperation = "lighter";
    light(tipX, tipY, 53 + strike * 82, 47 + strike * 67, .44 + .51 * strike);
    light(tipX, tipY, 84 + strike * 190, 2 + strike * 4, .37 + .55 * strike, -.097);
    light(tipX + 75, 914, 222, 15, .2 + .44 * strike, -.1);
    light(693, 844, 428, 37, .23 + .41 * strength, -.118, halo);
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
