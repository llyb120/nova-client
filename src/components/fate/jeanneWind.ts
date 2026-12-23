import { jeanneCuts, type Cut } from "./jeanneRig";
import type { Painter } from "./motion";

type Ink = CanvasRenderingContext2D;
const { cos, sin, min, max, PI } = Math;
const tau = PI * 2;
const clamp = (s: number) => max(0, min(1, s));
const fract = (s: number) => s - Math.floor(s);

function layer(width: number, height: number) {
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  return canvas.getContext("2d", { willReadFrequently: true })!;
}

// Fill just the occluded strips. Push neighbouring sky/ground colours into
// the cut from fine to coarse scales, once per scene, never during playback.
function backdrop(img: HTMLImageElement, cuts: Cut[]) {
  const w = img.naturalWidth, h = img.naturalHeight;
  const plate = layer(w, h);
  plate.drawImage(img, 0, 0);
  plate.globalCompositeOperation = "destination-out";
  plate.lineJoin = "round";
  plate.lineWidth = 7;
  for (const [, pin, tip, top, bottom, , outline] of cuts) {
    const mask = new Path2D(outline);
    plate.save();
    plate.beginPath();
    plate.rect(pin, top, tip - pin, bottom - top);
    plate.clip();
    plate.fill(mask);
    plate.stroke(mask);
    plate.restore();
  }
  const levels = [plate];
  for (let step = 2; step <= 256; step *= 2) {
    const small = layer(Math.ceil(w / step), Math.ceil(h / step));
    small.drawImage(levels[levels.length - 1].canvas, 0, 0, small.canvas.width, small.canvas.height);
    levels.push(small);
  }
  for (let i = levels.length - 2; i >= 0; i--) {
    const ctx = levels[i];
    ctx.globalCompositeOperation = "destination-over";
    ctx.drawImage(levels[i + 1].canvas, 0, 0, ctx.canvas.width, ctx.canvas.height);
  }
  plate.drawImage(img, 0, 0);
  return plate.canvas;
}

function ribbon(img: HTMLImageElement, [kind, pin, tip, top, bottom, travel, outline]: Cut, phase: number) {
  const dir = Math.sign(tip - pin), left = min(tip, pin);
  const w = Math.abs(pin - tip), h = bottom - top;
  const texture = layer(w, h);
  texture.translate(-left, -top);
  const mask = new Path2D(outline);
  texture.lineJoin = "round";
  texture.lineWidth = 9;
  texture.fill(mask);
  texture.stroke(mask);
  texture.globalCompositeOperation = "source-in";
  texture.drawImage(img, 0, 0);
  const hair = kind === "hair", flag = kind === "flag";
  const painted = hair ? null : layer(w, h);
  const knots = Math.ceil(w / 9);
  const x = new Float32Array(knots + 1);
  const y = new Float32Array(knots + 1);
  const stretch = new Float32Array(knots + 1);
  const span = w / knots, cropped = tip === 0 || tip === img.naturalWidth;
  const drape = kind === "cape" ? .78 : hair ? 1.14 : 1;

  return (g: Ink, t: number, gust: number, scale: number) => {
    // The pin is immobile. A transverse wave runs down the cloth and a
    // second, quicker ripple twists the trailing edge. Integrate the projected
    // length so a fold in depth shortens the fabric instead of stretching it.
    const beat = t * drape + phase + .32 * sin(t * .43 + phase);
    const shade = painted?.createLinearGradient(dir > 0 ? 0 : w, 0, dir > 0 ? w : 0, 0);
    let depth = 0;
    for (let i = 0; i <= knots; i++) {
      const s = i / knots, wave = beat - s * (hair ? 5.1 : flag ? 7.4 : 5.9);
      const a = travel * s * (.35 + .65 * s) * gust;
      const lift = a * (.76 * sin(wave) + .23 * sin(1.8 * wave + .4 * beat) - .16);
      const z = a * (.56 * cos(wave) + .15 * sin(2.5 * wave));
      const twist = s * sin(wave + 1.1) * (hair ? .08 : .29) * gust;
      const lens = 920 / (920 - z);
      stretch[i] = lens * cos(twist);
      y[i] = lift * lens + h * .5 * (1 - stretch[i]);
      // Continue off-frame cloth through the upper/lower crop.
      if (top === 0) y[i] = min(y[i], 0);
      if (bottom === img.naturalHeight) y[i] = max(y[i], h * (1 - stretch[i]));
      const dz = z - depth;
      if (i) {
        const dy = y[i] - y[i - 1];
        x[i] = x[i - 1] + Math.sqrt(max(span * span * .31, span * span - dz * dz - dy * dy));
      }
      const normal = dz / span + twist * .58;
      shade?.addColorStop(s, normal > 0 ? `rgba(255,222,176,${normal * .23})` : `rgba(17,8,44,${-normal * .36})`);
      depth = z;
    }
    if (painted && shade) {
      painted.globalCompositeOperation = "copy";
      painted.drawImage(texture.canvas, 0, 0);
      painted.globalCompositeOperation = "source-atop";
      painted.fillStyle = shade;
      painted.fillRect(0, 0, w, h);
    }
    // Sample one column per display pixel. Adjacent columns share the same
    // boundary, even on a scaled phone canvas. No triangle seams or readback.
    const cloth = painted?.canvas ?? texture.canvas;
    const width = (cropped ? w : x[knots]) * scale;
    const base = Math.round(pin * scale);
    let k = 1;
    for (let col = 0; col < width; col++) {
      const u = (col + .5) * x[knots] / width;
      while (k < knots && x[k] < u) k++;
      const f = (u - x[k - 1]) / (x[k] - x[k - 1]);
      const sy = y[k - 1] + (y[k] - y[k - 1]) * f;
      const zoom = stretch[k - 1] + (stretch[k] - stretch[k - 1]) * f;
      const sx = (k - 1 + f) * span;
      const sw = min(w, 1 / scale);
      g.drawImage(cloth, max(0, min(w - sw, (dir > 0 ? sx : w - sx) - sw / 2)), 0, sw, h,
        dir > 0 ? base + col : base - col - 1, (top + sy) * scale, 1, h * scale * zoom);
    }
  };
}

export function jeanneWind(g: Ink, img: HTMLImageElement, dark: boolean, closeup: boolean): Painter {
  const cuts = jeanneCuts(dark, closeup);
  const plate = backdrop(img, cuts);
  const silk = cuts.map((cut, i) => ribbon(img, cut, i * 1.17));
  return {
    source: img,
    paint(t, w, h) {
      const scale = g.canvas.width / w;
      g.resetTransform();
      g.drawImage(plate, 0, 0, g.canvas.width, g.canvas.height);
      const beat = t * (dark ? 4.8 : 3.65);
      // Start on the still frame revealed by the last panel, even on a slow decode.
      const arrival = .5 - .5 * cos(PI * min(t / .62, 1));
      const gust = arrival * (.82 + .24 * sin(t * 1.85) + .18 * cos(t * 3.1) + .11 * sin(t * .79));
      for (const draw of silk) draw(g, beat, gust, scale);
      g.setTransform(scale, 0, 0, scale, 0, 0);
      atmosphere(g, t, w, h, dark, closeup);
      if (arrival < 1) {
        g.globalAlpha = 1 - arrival;
        g.drawImage(img, 0, 0);
        g.globalAlpha = 1;
      }
      if (!g.canvas.classList.contains("ready")) g.canvas.classList.add("ready");
    },
  };
}

// Light follows the painted vault and eclipse. Keep the centre of the sun black.
function glow(g: Ink, x: number, y: number, size: number, colour: string, rim = 0) {
  const light = g.createRadialGradient(x, y, 0, x, y, size);
  if (rim) light.addColorStop(rim - .035, colour + "00");
  light.addColorStop(rim, colour);
  light.addColorStop(rim + (1 - rim) * .29, colour + "64");
  light.addColorStop(1, colour + "00");
  g.fillStyle = light;
  g.fillRect(x - size, y - size, size * 2, size * 2);
}

function gleam(g: Ink, x: number, y: number, r: number) {
  glow(g, x, y, r * 1.6, "#ffb439");
  g.fillStyle = "#fffbe3";
  g.beginPath();
  g.moveTo(x, y - r);
  g.quadraticCurveTo(x + 1, y - 1, x + r * .7, y);
  g.quadraticCurveTo(x + 1, y + 1, x, y + r);
  g.quadraticCurveTo(x - 1, y + 1, x - r * .7, y);
  g.quadraticCurveTo(x - 1, y - 1, x, y - r);
  g.fill();
}

function sanctuary(g: Ink, t: number, closeup: boolean) {
  if (closeup) {
    g.globalAlpha = .42 + .32 * sin(t * 1.8);
    gleam(g, 663, 99, 19);
    glow(g, 784, 59, 136, "#ffb058");
    return;
  }
  g.globalAlpha = .3 + .2 * sin(t * 1.5);
  glow(g, 701, 179, 155, "#ffc45f");
  gleam(g, 701, 112, 34);
  // A slow sweep of broken sunlight from the cloud bank to the cathedral.
  for (let i = 0; i < 6; i++) {
    const drift = sin(t * .77 + i * 1.8);
    g.save();
    g.translate(776 + i * 89 + drift * 16, 419 + 22 * cos(i));
    g.transform(1, 0, -.95 + i * .065 + drift * .065, 1, 0, 0);
    g.scale(i % 2 ? .074 : .18, 1);
    g.globalAlpha = .13 + .09 * drift;
    glow(g, 0, 115, 215, "#ffdb87");
    g.restore();
  }
  for (let i = 0; i < 8; i++) {
    const p = fract(.18 * t + i * .382);
    const outer = i >= 4;
    const u = 1 - p;
    g.globalAlpha = sin(PI * p) ** 2 * (.63 + .36 * cos(t * 4.3 + i));
    gleam(g, 701 + (i % 2 ? -1 : 1) * (2 * u * p * (outer ? 215 : 130) + p * p * (outer ? 284 : 132)),
      u * u * (outer ? -58 : 86) + 2 * u * p * (outer ? -4 : 147) + p * p * (outer ? 312 : 327), 11 + 8 * p);
  }
}

function eclipse(g: Ink, t: number, closeup: boolean) {
  const pulse = .5 + .3 * sin(2.2 * t) + .18 * sin(3.9 * t);
  if (closeup) {
    g.globalAlpha = .34 + .37 * pulse;
    glow(g, 119, 411, 129, "#ff3922");
    glow(g, 267, 190, 55, "#ff6725");
    return;
  }
  g.globalAlpha = .23 + .43 * pulse;
  glow(g, 1218, 164, 190, "#ff2014", 53 / 190);
  glow(g, 940, 692, 220, "#ff3b0a");
  for (let i = 0; i < 3; i++) {
    const a = t * .6 + i * 2.1 + .17 * sin(t * 1.8 + i);
    glow(g, 1218 + 56 * cos(a), 164 + 56 * sin(a), 19, "#ff6b19");
    const p = fract(t * .27 + i * .38);
    g.globalAlpha = sin(p * PI) * .79;
    glow(g, [763, 994, 1160][i] - p * [320, 182, 114][i],
      [501, 537, 557][i] - p * [313, 177, 117][i], 44, "#ff2818");
  }
}

function atmosphere(g: Ink, t: number, w: number, h: number, dark: boolean, closeup: boolean) {
  g.save();
  g.globalCompositeOperation = "lighter";
  if (dark) eclipse(g, t, closeup);
  else sanctuary(g, t, closeup);
  // Distant motes drift slowly. Nearby ash streaks cross the wind at the
  // height of the battle, while flakes of gold turn as they descend.
  const count = closeup ? 47 : dark ? 138 : 96;
  const faceX = closeup ? (dark ? 366 : 464) : dark ? 1486 : 311;
  const faceY = closeup ? (dark ? 96 : 118) : dark ? 340 : 395;
  for (let i = 0; i < count; i++) {
    const depth = fract(i * .618);
    const near = depth > .88;
    const p = fract(t * (dark ? .19 : .108) * (.57 + depth) + i * .397);
    const phase = i * 1.81 + t * (1.3 + depth);
    const dx = dark ? -p * (.18 + depth * .36) : .048 * cos(phase * .58) - p * .1;
    const x = fract(i * .773 + dx) * w;
    const y = (dark ? .95 - p * (.28 + .69 * fract(i * .443)) : .02 + p * .89) * h + 14 * sin(phase);
    const r = (closeup ? .78 : 1) * (.53 + depth * 1.55);
    const clear = clamp((Math.hypot(x - faceX, y - faceY) - (closeup ? 46 : 27)) / 30);
    if (!clear || (dark && !closeup && Math.hypot(x - 1218, y - 164) < 54)) continue;
    g.globalAlpha = clear * sin(p * PI) * (.68 + .31 * cos(phase * 1.7));
    if (near) glow(g, x, y, 10 * r, dark ? "#ff2508" : "#ffb22a");
    if (!dark && i % 7 === 0) {
      gleam(g, x, y, 6 * r);
      continue;
    }
    g.fillStyle = dark ? (near ? "#ff7028" : "#ff4318") : "#fff2bd";
    const length = r * (near ? 7 : 2.1);
    const dy = dark ? length * (.38 + .23 * sin(phase)) : length * .82 * sin(phase);
    g.beginPath();
    g.moveTo(x - length, y - dy);
    g.quadraticCurveTo(x, y + r * 2, x + length, y + dy);
    g.quadraticCurveTo(x, y - r, x - length, y - dy);
    g.fill();
  }
  g.restore();
}
