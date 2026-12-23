import type { FateScene } from "./chapters";

const tau = Math.PI * 2,
  mod = (v: number, m: number) => ((v % m) + m) % m;
export function drawHeader(
  c: CanvasRenderingContext2D,
  w: number,
  h: number,
  scene: FateScene["key"],
  clock: number,
  p: number,
) {
  c.clearRect(0, 0, w, h);
  if (!w || !h) return;
  const burst = Math.min(1, p * 7) * Math.min(1, (1 - p) * 2.35);
  const level = 0.55 + burst * 0.45;
  const lance = scene === "lancer";
  const avenger = scene === "jeanne-alter";
  const archer = scene === "archer";
  const moon = scene === "assassin";
  const t = clock;
  c.save();
  const count = w < 520 ? 23 : 41;
  for (let k = 0; k < count; k++) {
    let v = mod(0.618 * k + 0.43, 1),
      f = mod(0.1743 * k + 0.16, 1),
      speed = 0.68 + mod(0.413 * k, 1);
    const life = mod(k * 0.277 + t * 0.19, 1);
    const z = 0.35 + 0.65 * v;
    c.save();
    if (lance) {
      const y = mod(f * (h + 24) + speed * 120 * t, h + 24);
      const x = (.32 + v * .72) * w - .21 * y;
      c.globalAlpha = (.08 + .2 * z) * level;
      c.strokeStyle = "#bfdcff";
      c.beginPath();
      c.moveTo(x, y);
      c.lineTo(x + 4 * z, y - 20 * z);
      c.stroke();
    } else if (!archer && !avenger) {
      const x = mod(v * w - 28 * speed * t + Math.sin(t + v * 12) * 18, w * 0.7) + w * 0.31;
      const y = mod(f * h + speed * 17 * t + 12 * Math.sin(v * 14 + t * 1.4), h + 18) - 9;
      c.translate(x, y);
      c.globalAlpha = level * (0.25 + 0.7 * Math.sin(life * Math.PI));
      if (k % 3 === 0 && (scene === "avalon" || scene === "camlann" || moon)) {
        c.rotate(t * speed + f * 16);
        c.scale(z * (w < 600 ? 5 : 8), z * 6 * Math.cos(t + k));
        c.fillStyle = scene === "camlann" ? "#d98942" : moon ? "#f0caff" : k % 2 ? "#ffefde" : "#fff9fe";
        c.beginPath();
        c.moveTo(-1, 0);
        c.quadraticCurveTo(0.22, -1.05, 1, 0);
        c.quadraticCurveTo(0.55, 0.81, -1, 0);
        c.fill();
      } else {
        c.fillStyle = k % 2 ? "#fffef6" : scene === "excalibur" ? "#91e8ff" : moon ? "#b6ceff" : "#ffda73";
        c.shadowColor = moon ? "#9588ff" : "#e6ab35";
        c.shadowBlur = 5;
        if (k % 5 === 0) {
          c.beginPath();
          for (let j = 0; j < 8; j++) {
            let a = (j * Math.PI) / 4,
              r = (j % 2 ? 1.1 : 5) * z;
            c.lineTo(Math.sin(a) * r, Math.cos(a) * r * 1.4);
          }
          c.fill();
        } else {
          c.beginPath();
          c.arc(0, 0, z * 2, 0, tau);
          c.fill();
        }
      }
    } else {
      const zed = 1.1 - mod(v + t * 0.58 * speed, 1),
        dx = (v - 0.45) * w * 0.54,
        dy = (f - 0.5) * h * 1.4;
      const x = w * 0.63 + dx / zed,
        y = h * 0.61 + dy / zed;
      c.translate(x, y);
      c.rotate(Math.atan2(dy, dx));
      c.globalAlpha = level * (0.35 + 0.62 * Math.sin(life * Math.PI));
      let len = (k % 4 === 0 ? 12 * z : 3 * z) / zed;
      let g = c.createLinearGradient(-len, 0, 1, 0);
      g.addColorStop(0, avenger ? "#9caaff00" : "#dd280000");
      g.addColorStop(0.65, avenger ? "#a5afde" : "#ff6026");
      g.addColorStop(1, avenger ? "#f2f4ff" : "#ffecac");
      c.fillStyle = g;
      c.shadowColor = avenger ? "#9da9ec" : "#ff520f";
      c.shadowBlur = 6;
      c.beginPath();
      c.moveTo(-len, 0);
      c.lineTo(0, -1.4 * z);
      c.lineTo(2, 0);
      c.lineTo(0, 1.4 * z);
      c.fill();
    }
    c.restore();
  }
  if (p < 0.9) {
    const cool = avenger || moon;
    const dx = w * (0.27 + 0.81 * (1 - Math.pow(1 - p, 2.1)));
    const g = c.createLinearGradient(dx - w * 0.43, 0, dx, 0);
    g.addColorStop(0, avenger ? "#cbd0eb00" : "#fff00000");
    g.addColorStop(0.85, lance ? "#ff1645" : archer ? "#ff673a" : cool ? "#adabff" : "#ffd352");
    g.addColorStop(1, cool ? "#f6fcff" : "#fff6d3");
    c.globalAlpha = burst;
    c.shadowColor = lance ? "#ff0a3d" : archer ? "#ff4220" : cool ? "#9b87ff" : "#ffbc3d";
    c.shadowBlur = 6;
    c.fillStyle = g;
    c.fillRect(dx - w * 0.43, h - 4, w * 0.43, 1.6);
  }
  c.restore();
}
