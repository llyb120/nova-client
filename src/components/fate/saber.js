import { lights } from "./chapters";
const tau = Math.PI * 2,
  mod = (v, m) => ((v % m) + m) % m;

export function paintSaber(ctx, plane, chapter, clock) {
  function haze(x, y, r, col, a, aspect = 1) {
    if (a < 0.002) return;
    ctx.save();
    ctx.translate(x, y);
    ctx.scale(1, aspect);
    const g = ctx.createRadialGradient(0, 0, 0, 0, 0, r);
    g.addColorStop(0, col);
    g.addColorStop(0.44, col + "96");
    g.addColorStop(1, col + "00");
    ctx.fillStyle = g;
    ctx.globalAlpha = a;
    ctx.fillRect(-r, -r, 2 * r, 2 * r);
    ctx.restore();
  }
  function mote(x, y, r, angle, alpha, color, leaf = false) {
    if (alpha < 0.01) return;
    ctx.save();
    ctx.translate(x, y);
    ctx.rotate(angle);
    ctx.scale(r, r * (0.4 + 0.6 * Math.abs(Math.sin(angle * 1.34))));
    ctx.globalAlpha = alpha;
    ctx.fillStyle = color;
    ctx.beginPath();
    ctx.moveTo(-1, 0);
    if (leaf) {
      ctx.quadraticCurveTo(0, -0.82, 1, 0);
      ctx.quadraticCurveTo(0, 0.8, -1, 0);
    } else {
      ctx.bezierCurveTo(-0.22, -0.52, 0.62, -0.88, 0.98, -0.2);
      ctx.lineTo(0.75, -0.04);
      ctx.quadraticCurveTo(0.96, 0.69, -1, 0);
    }
    ctx.fill();
    ctx.globalAlpha = alpha * 0.65;
    ctx.fillStyle = leaf ? "#9e4424" : "#fff";
    ctx.beginPath();
    ctx.moveTo(-1, 0);
    ctx.quadraticCurveTo(0.36, 0.02, 0.87, -0.1);
    ctx.quadraticCurveTo(0.7, 0.48, -1, 0);
    ctx.fill();
    ctx.restore();
  }
  function star(x, y, r, alpha) {
    if (alpha < 0.01) return;
    ctx.save();
    ctx.translate(x, y);
    ctx.globalAlpha = alpha;
    ctx.fillStyle = "#fff8c2";
    ctx.beginPath();
    for (let j = 0; j < 8; j++) {
      let a = (j * tau) / 8,
        s = j % 2 ? r * 0.18 : r;
      ctx.lineTo(Math.cos(a) * s, Math.sin(a) * s * 1.4);
    }
    ctx.fill();
    ctx.restore();
  }

  const { x, y, scale } = plane,
    t = clock;
  if (!scale) return;
  ctx.save();
  ctx.translate(x, y);
  ctx.scale(scale, scale);
  ctx.beginPath();
  ctx.rect(0, 0, 1672, 941);
  ctx.clip();
  const wave = 0.5 + 0.5 * Math.sin(t * 1.4),
    [ax, ay] = lights[chapter];
  ctx.globalCompositeOperation = "screen";
  if (chapter < 2) {
    if (chapter === 0) {
      haze(ax, ay, 106, "#ffda77", 0.21 + 0.24 * wave);
      star(ax, ay, 9 + 9 * wave, 0.89);
    }
    for (let n = 0; n < 6; n++) {
      const a = ax - 230 + n * 94 + 14 * Math.sin(t * 0.57 + n * 0.91),
        d = chapter ? 270 : -290;
      const ray = ctx.createLinearGradient(a, 0, a + d, 680);
      ray.addColorStop(0, "#fffdd9");
      ray.addColorStop(1, "#fffdd900");
      ctx.fillStyle = ray;
      ctx.globalAlpha = (chapter ? 0.085 : 0.12) * (0.55 + 0.45 * Math.sin(t * 0.61 + n));
      ctx.beginPath();
      ctx.moveTo(a, 0);
      ctx.lineTo(a + 23, 0);
      ctx.lineTo(a + d + 98, 680);
      ctx.lineTo(a + d - 20, 680);
      ctx.fill();
    }
    for (let n = 0; n < 85; n++) {
      const v = mod(n * 0.311 + t * (0.04 + 0.008 * (n % 5)), 1);
      const px = chapter ? 550 + mod(n * 149.5 + t * 11, 1060) : ax + Math.sin(n * 19 + t * 0.51) * (75 + v * 243);
      const py = chapter ? v * 690 : ay + 40 - v * 475;
      star(
        px,
        py,
        (chapter ? 1.3 : 2.2) + (n % 5) * 0.96,
        Math.sin(v * Math.PI) * (0.45 + 0.43 * Math.sin(t * 1.61 + n)),
      );
    }
  } else if (chapter === 3) {
    for (let i = 0; i < 4; i++) {
      const f = mod(t * 0.19 + i / 4, 1);
      ctx.strokeStyle = "#bbecff";
      ctx.lineWidth = 2.3 * (1 - f) + 0.55;
      ctx.globalAlpha = 0.78 * Math.sin(Math.PI * f);
      ctx.beginPath();
      ctx.ellipse(ax, ay, f * 158 + 3, f * 15 + 1, 0, 0, Math.PI * 2);
      ctx.stroke();
    }
    for (let i = 0; i < 48; i++) {
      const f = mod(i * 0.618 + t * 0.15, 1);
      star(
        ax + Math.sin(i * 34) * 230,
        ay + Math.sin(i * 9) * 47 + 19 * f,
        1 + (i % 5),
        0.8 * Math.sin(f * Math.PI) ** 4,
      );
    }
  } else {
    const end = chapter === 4;
    haze(ax, ay, 162, end ? "#ffffdf" : "#ffbb70", 0.14 + 0.18 * wave);
    ctx.globalCompositeOperation = "source-over";
    for (let n = 0; n < (end ? 52 : 27); n++) {
      const v = mod(n * 0.618 + t * (end ? 0.064 : 0.093) * (1 + (n % 4) * 0.16), 1);
      const px = end ? 1692 - 1155 * v : 605 + ((n * 83) % 1200) - 330 * v + 55 * Math.sin(n + v * 12);
      const py = end
        ? 153 + ((n * 141) % 584) + 54 * Math.sin(n + v * 9) - 100 * v
        : v * 740 + 23 * Math.sin(n + v * 10);
      const color = end ? (n % 3 ? "#fffef5" : "#ffcfdd") : n % 3 ? "#bd6228" : "#ee9b39";
      mote(px, py, 4 + (n % 11), t * (1.1 + (n % 5) * 0.21) + n, Math.sin(Math.PI * v) * 0.84, color, !end);
    }
  }
  ctx.restore();
}
