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

// Asymmetric hooked trails in weapon coordinates. The upper one breaks off
// before it could cover the eyes. The lower one follows the wet ground.
const thorns = new Path2D(
  "M5 0 Q91 -58 189 -75 Q285 -96 345 -153 L322 -123 C416 -212 521 -94 706 -247 " +
  "Q619 -165 537 -159 L591 -156 C439 -166 368 -90 265 -73 L282 -85 Q122 -69 5 0Z " +
  "M301 -100 Q373 -123 401 -229 L391 -173 Q451 -267 561 -278 Q444 -252 397 -151Z " +
  "M22 0 C202 58 255 130 426 115 L403 129 Q525 130 615 91 Q554 134 481 142 " +
  "L528 147 C379 144 232 118 142 57 Q66 23 22 0Z " +
  "M493 133 C617 97 704 192 800 149 L779 165 Q899 166 1033 79 " +
  "Q901 193 701 174 L753 162 Q669 162 596 137 Q556 124 493 133Z " +
  "M681 8 Q804 -88 900 -48 L869 -49 Q932 -31 1022 -68 Q953 -16 858 -42 Q785 -62 681 8Z",
);
const veins = new Path2D(
  "M15 -9 Q150 -62 245 -79 L258 -85 L260 -83 L293 -96 Q333 -107 381 -147 " +
  "L388 -164 L394 -162 Q415 -213 475 -245 L509 -267 M384 -152 Q470 -177 523 -157 L589 -185 " +
  "M67 20 L161 64 Q280 123 387 120 L438 129 L467 124 L484 131 L508 123 Q558 101 628 141 " +
  "L681 160 L711 155 Q849 198 984 109 M704 0 Q792 -58 853 -43 L875 -39 Q925 -25 983 -55",
);
const cycle = 8.4;
function smooth(t: number, from: number, to: number) {
  const x = min(1, max(0, (t - from) / (to - from)));
  return x * x * (3 - 2 * x);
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

  function trails(time: number, strength: number, pinch: number) {
    const spread = (.41 + .59 * strength) * (1 - .94 * pinch);
    const flicker = sin(5 * time) * .06 + sin(11 * time) * .024;
    ctx.save();
    ctx.scale(1, spread * (1 + flicker));
    const front = 1060 - fract(time * .97) * 1660;
    const ink = ctx.createLinearGradient(front, 0, front + 570, 0);
    ink.addColorStop(0, "#b300228a");
    ink.addColorStop(.34, "#ff003d");
    ink.addColorStop(.43, "#ffc7bd");
    ink.addColorStop(.6, "#fa0028");
    ink.addColorStop(1, "#ba002567");
    const opacity = (.17 + .77 * strength) * (1 - pinch);
    ctx.fillStyle = ink;
    ctx.globalAlpha = opacity;
    ctx.fill(thorns);
    light(391, -155, 205, 56, opacity * .72, -.33, halo);
    light(279, 101, 155, 49, opacity * .65, .26, halo);
    light(783, 156, 184, 51, opacity * .66, -.26, halo);
    // Splinters of light travel toward the point, not out of the screen.
    ctx.lineDashOffset = 1060 * time;
    ctx.setLineDash([93, 6, 12, 27, 49, 112, 4, 64]);
    energy(veins, 1.96, opacity, "#ff7e8b");
    ctx.restore();
  }

  // Draw the hot core along the engraved knot, over the ridge, then the tip.
  function charge(time: number, strength: number, pinch: number, strike: number, front: number) {
    ctx.save();
    ctx.translate(tipX, tipY);
    ctx.rotate(angle);
    ctx.globalCompositeOperation = "lighter";
    const flow = ctx.createLinearGradient(front - 540, 0, front + 680, 0);
    flow.addColorStop(0, "#fc002a70");
    flow.addColorStop(.32, "#ff204e");
    flow.addColorStop(.44, "#fffaf3");
    flow.addColorStop(.54, "#ff97aa");
    flow.addColorStop(1, "#ff01333d");
    energy(shaft, 1.6 + strength * 1.8, .54 + .42 * strength, flow);
    energy(knot, 2.7 + strength * 2.5, .5 + .47 * strength, flow);
    energy(bevel, 1.7 + strength * 1.8, .49 + .48 * strength, flow);
    light(1240, 0, 165, 38, .18 + .37 * strength);
    light(900, 0, 125, 50, .14 + .27 * strength);
    light(660, -19, 80, 38, .27 + .45 * strength);
    light(382, 0, 422, 156, .22 + .48 * strength, 0, halo);
    light(1030, 0, 348, 68, .17 + .43 * strength, 0, halo);
    light(front, 0, 232, 48, strength);
    light(342, 0, 510, 7, .85 * pinch);
    trails(time, strength, pinch);
    ctx.restore();

    ctx.globalCompositeOperation = "lighter";
    light(tipX, tipY, 56 + strike * 135, 40 + strike * 97, .4 + .53 * strike);
    light(tipX, tipY, 82 + strike * 383, 2 + strike * 6, .41 + strike * .58, -.097);
    light(tipX + 75, 914, 222, 15, .12 + .67 * strike, -.1);
    light(706, 846, 428, 32, .11 + .49 * strength, -.118);
    light(1033, 526, 104, 52, .25 * strength, -.37);
    light(1202, 370, 92, 52, .17 * strength, -.42);
  }

  return (seconds: number) => {
    const t = seconds % cycle;
    const insert = gaze.naturalWidth ? smooth(seconds, .52, .75) * smooth(seconds, 2.16, 1.99) : 0;
    const lock = smooth(t, .34, 1.55) * smooth(t, 5.32, 4.1);
    const still = smooth(t, .88, 1.58) * smooth(t, 4.58, 4.14);
    const pinch = smooth(t, 3.14, 3.72) * smooth(t, 4.61, 4.21);
    const strike = smooth(t, 3.59, 3.79) * smooth(t, 4.79, 4.25);
    const strength = smooth(t, 1.88, 3.43) * smooth(t, 5.66, 4.3);
    const front = 1372 * (1 - smooth(t, 2.23, 3.76) + smooth(t, 5.63, 6.85));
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
    charge(time + .96 * strength, strength, pinch, strike, front);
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
