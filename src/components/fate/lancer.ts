import type { Plane } from "./motion";

type Context = CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D;
type Gaze = HTMLImageElement | ImageBitmap | null;

// Use the same CPU-backed renderer in a worker and in the in-page fallback.
function surface(width: number, height: number): Context {
  if (typeof document === "undefined") {
    return new OffscreenCanvas(width, height).getContext("2d", { willReadFrequently: true })!;
  }
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  return canvas.getContext("2d", { willReadFrequently: true })!;
}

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

// Work in spear coordinates. The narrow strip keeps the cost independent of
// the display resolution. The point is at x=0 and the open hand at x=933.
function createAura() {
  const w = 576, h = 216;
  const c = surface(w, h), strip = c.canvas;
  const step = 3, axis = 116, left = -54;
  const pixels = c.createImageData(w, h);
  const data = pixels.data;
  // Blur only at 1/12 scale. This way the red spill follows each moving
  // fold, including the pieces that have already left the blade.
  const b = surface(w / 4, h / 4), bloom = b.canvas;
  b.filter = "blur(3.5px)";
  const columns = Array.from({ length: w }, (_, i) => {
    const x = left + step * (i + .5);
    const radius = x < 650 ? min(max(0, x * .14), 46, 17 + (650 - x) * .24) : 17 - .008 * (x - 650);
    const front = smooth(x, 1080, 690);
    const spread = (34 + 119 * front) * (.26 + .74 * smooth(x, -32, 370));
    // Keep the eyes and both hands clear of the strongest light.
    const upper = spread * (1 - .69 * pulse(x, 1117, 98));
    // At the point, let the lower folds taper into the surface of the water.
    const water = (936 - tipY - x * sin(angle)) / Math.cos(angle);
    const lower = min(spread * (.84 - .64 * pulse(x, 932, 92)), (water - radius) * .62);
    const grip = smooth(x, left, 5) * smooth(x, 1660, 1590) * smooth(Math.abs(x - 1438), 27, 68);
    const palm = grip * smooth(Math.abs(x - 945), 37, 81);
    return { x, radius, front, upper, lower, grip, palm };
  });

  return (ctx: Context, seconds: number, strength: number, strike: number) => {
    data.fill(0);
    for (let i = 0; i < w; i++) {
      const { x, radius, front, upper, lower, grip, palm } = columns[i];
      if (!grip) continue;
      // A pressure wave runs from the palm into the point. The loose outer
      // folds stream back along the shaft and break away on either side.
      const wave = noise(x / 280 + seconds * 2.2, seconds * .75);
      const surge = smooth(wave, -.28, .4);
      const size = .82 + strength * .27 + .19 * wave;
      const start = max(0, Math.floor(axis - (radius + upper * size * 1.5) / step));
      const end = min(h, Math.ceil(axis + (radius + lower * size * 1.5) / step));
      const gain = (.24 + .59 * front + .17 * surge) * (.73 + .27 * strength);
      const u = x / 119 - 2.2 * seconds;
      const point = smooth(x, 630, 50) * strike;
      for (let j = start; j < end; j++) {
        const y = step * (j + .5 - axis);
        const d = Math.abs(y) - radius;
        const span = (y < 0 ? upper : lower) * size;
        const r = max(0, d) / span;
        const side = y < 0 ? 0 : 31;
        const v = Math.abs(y) / 76 + side - 1.7 * seconds;
        const roll = noise(u - .38 * r, v);
        const curl = noise(u * 1.69 + roll * 1.43, v * 1.96 + seconds * .61);
        const bend = roll * 1.6 + curl * .8;
        const fold = noise(u * 1.24 + bend - r * .41, v * 1.24 - bend);
        const wisp = noise(u * 2.5 + fold * 2.1, v * 4.2 + bend * 1.6);
        const density = .37 - r + .2 * wave +
          (1.29 * fold + .71 * roll + .54 * wisp) * min(1.24, r * 2.15 + .34);
        if (density < -.31 && d > 53) continue;

        // Broad red silhouettes, a much softer rose interior and very little
        // white except at the point. Let the painted metal show through.
        const core = smooth(density - .62 * r + .26 * surge + .18 * point, .21, .85);
        const inner = smooth(d, 61, 2) * front * (.46 + .39 * strength);
        const rose = inner + (1 - inner) * core;
        const body = smooth(density, -.078, .048);
        const veil = smooth(density, -.31, .32);
        const mask = (y < 0 ? grip : palm) * smooth(r, 1.5, 1.1);
        const steel = .11 + .89 * smooth(d, -radius * .65, 7);
        const k = (j * w + i) * 4;
        data[k] = 255;
        data[k + 1] = 1 + rose * (44 + 52 * point);
        data[k + 2] = 17 + rose * (151 + 29 * point);
        const emission = gain * (46 * veil + 101 * body + 53 * core);
        const base = (33 + 24 * front * strength) * smooth(d, 53, -8);
        data[k + 3] = mask * steel * (emission + base);
      }
    }
    c.putImageData(pixels, 0, 0);
    b.clearRect(0, 0, bloom.width, bloom.height);
    b.drawImage(strip, 0, 0, bloom.width, bloom.height);
    ctx.drawImage(strip, left, -axis * step, w * step, h * step);
    ctx.save();
    ctx.globalCompositeOperation = "lighter";
    ctx.globalAlpha = .7;
    ctx.drawImage(bloom, left, -axis * step, w * step, h * step);
    ctx.restore();
  };
}

// Integrate the deceleration and release so each drop resumes where it stopped.
function rainTime(seconds: number, t: number) {
  const ramp = (u: number, length: number) => u <= 0 ? 0 : u < length ? u * u / (2 * length) : u - length / 2;
  const pause = (4.14 + 4.58) / 2 - (.88 + 1.58) / 2;
  return seconds - Math.floor(seconds / cycle) * pause - ramp(t - .88, .7) + ramp(t - 4.14, .44);
}

// Reuse the same pair of sprites for direct light and reflections.
function corona(red: boolean) {
  const c = surface(128, 128), glow = c.canvas;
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

export function renderSurge(ctx: Context, plane: Plane, gaze: Gaze) {
  const glow = corona(false), halo = corona(true);
  const aura = createAura();
  const fx = surface(1, 1), layer = fx.canvas;
  function light(ctx: Context, x: number, y: number, rx: number, ry: number, alpha: number, angle = 0, sprite = glow) {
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
    if (!gaze) return;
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
      light(ctx, 0, 56, 154, 52, .19 + .34 * lock + .38 * catchlight);
      light(ctx, -73 + 124 * lock, 25, 19 + 145 * catchlight, 7, .4 + .55 * catchlight);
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

  function diffuse(ctx: Context, seconds: number, strength: number, strike: number, wave: number, shadeAlpha: number) {
    if (shadeAlpha) {
      const shade = ctx.createLinearGradient(20, 0, 820, 0);
      shade.addColorStop(0, "#03061a00");
      shade.addColorStop(1, "#020614");
      ctx.fillStyle = shade;
      ctx.globalAlpha = shadeAlpha;
      ctx.fillRect(0, -plane.y / plane.scale, 1672, plane.h / plane.scale + 2 * plane.y / plane.scale);
      ctx.globalAlpha = 1;
    }
    ctx.save();
    ctx.translate(tipX, tipY);
    ctx.rotate(angle);
    aura(ctx, seconds, strength, strike);
    ctx.globalCompositeOperation = "lighter";

    light(ctx, 1135, 0, 632, 84, .19 + .06 * strength, 0, halo);
    light(ctx, 521, 0, 724, 321, .14 + .17 * strength, 0, halo);
    light(ctx, 320, 0, 480, 117, .06 + .16 * strength + .09 * wave);
    light(ctx, 168, 0, 258, 48, .14 + .55 * strike);
    light(ctx, 616, -12, 390, 41, .06 + .19 * strength + .15 * wave);
    ctx.restore();
    ctx.globalCompositeOperation = "lighter";
    light(ctx, tipX + 75, 914, 222, 15, .2 + .44 * strike, -.1);
    light(ctx, 693, 844, 428, 37, .12 + .25 * strength + .32 * wave, -.118, halo);
    light(ctx, 563, 860, 153, 6, .08 + .31 * wave, -.1);
  }

  function charge(seconds: number, strength: number, strike: number, shadeAlpha: number) {
    const wave = .5 + noise(seconds * 2.2, seconds * .75);
    // The aura and bloom have one sample per 3 and 12 painting pixels.
    // Composite the wide soft lights together before enlarging them once.
    // Painted edges, highlights, rain and the eye insert stay at full DPR.
    const matrix = ctx.getTransform();
    if (matrix.a <= 1) {
      ctx.save();
      diffuse(ctx, seconds, strength, strike, wave, shadeAlpha);
      ctx.restore();
    } else {
      const { width, height } = ctx.canvas;
      const w = Math.ceil(width * .5 / matrix.a), h = Math.ceil(height * .5 / matrix.a);
      if (layer.width !== w || layer.height !== h) {
        layer.width = w;
        layer.height = h;
      }
      fx.save();
      fx.clearRect(0, 0, w, h);
      fx.scale(w / width, h / height);
      fx.transform(matrix.a, 0, 0, matrix.d, matrix.e, matrix.f);
      diffuse(fx, seconds, strength, strike, wave, shadeAlpha);
      fx.restore();
      ctx.save();
      ctx.resetTransform();
      ctx.drawImage(layer, 0, 0, width, height);
      ctx.restore();
    }
    ctx.save();
    ctx.translate(tipX, tipY);
    ctx.rotate(angle);
    ctx.globalCompositeOperation = "lighter";
    const gleam = .15 + .14 * strength + .15 * wave;
    energy(shaft, 1.5, .14 + .15 * strength, "#ff5266");
    energy(knot, 3.5, gleam, "#ff6998");
    energy(bevel, 2.4, .21 + .35 * gleam, "#ff9fba");
    light(ctx, 0, 0, 46 + strike * 87, 41 + strike * 68, .45 + .55 * strike);
    ctx.restore();

    ctx.globalCompositeOperation = "lighter";
    light(ctx, 1069, 497, 154, 95, .09 + .13 * strength, -.37, halo);
    light(ctx, 1075, 495, 99, 49, .08 + .2 * strength, -.35);
    light(ctx, 982, 427, 103, 166, .08 + .18 * strength, -.46, halo);
    light(ctx, 1199, 347, 124, 73, .07 + .12 * strength, -.37, halo);
  }

  return (seconds: number) => {
    const t = seconds % cycle;
    const insert = gaze ? smooth(seconds, .52, .75) * smooth(seconds, 2.16, 1.99) : 0;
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
    ctx.save();
    charge(seconds, strength, strike, .37 * lock + .53 * insert);
    ctx.restore();
    if (insert) closeup(t, insert);
    rain(time, still);
    if (!insert) {
      const glint = pulse(t, 2.28, .14) + .32 * pinch;
      ctx.globalCompositeOperation = "lighter";
      light(ctx, 1172, 314, 16 + 50 * glint, 6, .18 + .32 * lock + .47 * glint, .29);
      light(ctx, 1252, 300, 20 + 71 * glint, 7, .21 + .31 * lock + .48 * glint, -.37);
    }
    ctx.restore();
  };
}
