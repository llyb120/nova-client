import { isMobileViewport } from "../../responsive";

// The atlas contains six rows of colour cels. The second column of the last
// row closes the eye shown in the first cell.
// Both storyboards are drawn left-to-right. Reverse the Avenger page once,
// except for the lettering, so the two attacks cross the same battlefield.
const H = 900;
const ink = "#0b0910", paper = "#fffdf6";
const { cos, sin, PI, min, max } = Math;
const range = (v: number, a: number, b: number) => min(1, max(0, (v - a) / (b - a)));
const rand = (i: number) => {
  const v = sin(i * 78.233 + 1.72) * 4331.5453;
  return v - Math.floor(v);
};
const box = (w: number) => [0, 0, w, 0, w, H, 0, H];

// [elapsed ms, storyboard position]. Equal positions pin the entire drawing,
// including the camera and debris. Each release starts on the very next pose.
const beats = [
  [0, 0], [340, 170], [580, 370], [720, 385], [1110, 550], // eyes open
  [1430, 815], [1690, 850], [1920, 1080], [2510, 1320],   // both lines of the invocation
  [2770, 1530], [3010, 1690], [3100, 1890], [3130, 1910], [3250, 1910], // plant the standard
  [3550, 2030], [3800, 2220], [4100, 2470],               // chase the weapon
  [4220, 2630], [4400, 2630], [4760, 2800], [5010, 3070], // first collision
  [5390, 3130], [5650, 3340], [6000, 3410], [6300, 3600], // resist, then give way
  [6430, 3755], [6650, 3755], [6900, 4010],               // break the panel
  [7330, 4240], [8200, 5000],                             // wide shot and return
] as const;
const [duration, finalPose] = beats[beats.length - 1];

function poseAt(elapsed: number) {
  for (let i = 1; i < beats.length; i++) {
    const [end, to] = beats[i];
    if (elapsed > end) continue;
    const [start, from] = beats[i - 1];
    return from + (to - from) * range(elapsed, start, end);
  }
  return finalPose;
}

export function playManga(stage: HTMLElement, canvas: HTMLCanvasElement, sheet: HTMLImageElement,
  dark: boolean, title: string, stop: () => void) {
  const ctx = canvas.getContext("2d", { alpha: false });
  if (!ctx) {
    stop();
    return;
  }
  const draw = manga(ctx, sheet, dark, title);
  // Use the same clock for camera, page artwork and the fade to the actual UI.
  // Never queue missed frames on a busy WebView.
  const clock = stage.animate([
    { opacity: 1, offset: 1 - 540 / duration }, { opacity: 0 },
  ], { duration, fill: "forwards" });
  clock.onfinish = stop;
  let task = 0, last = -1;
  const tick = () => {
    const time = poseAt(Number(clock.currentTime));
    if (time !== last && canvas.width && canvas.height) {
      last = time;
      draw(time);
    }
    task = requestAnimationFrame(tick);
  };
  const resize = () => {
    const w = canvas.clientWidth, h = canvas.clientHeight;
    if (!w || !h) return;
    const scale = min(devicePixelRatio, 1600 / max(w, h), Math.sqrt(1_360_000 / (w * h)));
    canvas.width = Math.round(w * scale);
    canvas.height = Math.round(h * scale);
    last = -1;
  };
  const observer = new ResizeObserver(resize);
  observer.observe(canvas);
  resize();
  tick();
  return () => {
    cancelAnimationFrame(task);
    observer.disconnect();
    clock.cancel();
    canvas.width = canvas.height = 0;
  };
}

function manga(g: CanvasRenderingContext2D, sheet: HTMLImageElement, dark: boolean, title: string) {
  const sw = sheet.naturalWidth / 2, sh = sheet.naturalHeight / 6;
  const accent = dark ? "#ff2152" : "#ffd473";
  const shade = dark ? "#230e22" : "#fcf7e9";
  const textInk = dark ? "#fff4e6" : "#262543";
  const [call, answer] = dark ? title.split("，") : [title.slice(0, 2), title.slice(2)];
  let w = 1600, time = 0, portrait = false;
  const r = (start: number, end: number) => range(time, start, end);
  const out = (start: number, end: number) => 1 - (1 - r(start, end)) ** 3;
  const rush = (start: number, end: number) => r(start, end) ** 3;
  function path(p: number[]) {
    g.beginPath();
    g.moveTo(p[0], p[1]);
    for (let i = 2; i < p.length; i += 2) g.lineTo(p[i], p[i + 1]);
    g.closePath();
  }
  function fill(p: number[], color: string) {
    path(p);
    g.fillStyle = color;
    g.fill();
  }
  function rim(p: number[], width: number) {
    path(p);
    g.strokeStyle = ink;
    g.lineWidth = width;
    g.stroke();
    g.strokeStyle = paper;
    g.lineWidth = width * .44;
    g.stroke();
  }
  // Crop the printed cell to its polygon, then aim at the specified landmark
  // on the drawing. The returned point follows the artwork through every zoom.
  function panel(id: number, p: number[], z: number, fx: number, fy: number,
    dx = .5, dy = .5, border = 0) {
    let l = Infinity, t = Infinity, b = -Infinity, right = -Infinity;
    for (let i = 0; i < p.length; i += 2) {
      l = min(l, p[i]); right = max(right, p[i]);
      t = min(t, p[i + 1]); b = max(b, p[i + 1]);
    }
    const width = right - l, height = b - t;
    const iw = max(width + 4, height * 2 + 8) * z, ih = iw / 2;
    const x = min(l - 1, max(right - iw + 1, l + width * dx - iw * fx));
    const y = min(t - 1, max(b - ih + 1, t + height * dy - ih * fy));
    g.save();
    path(p);
    g.clip();
    g.drawImage(sheet, id % 2 * sw, Math.floor(id / 2) * sh, sw, sh, x, y, iw, ih);
    g.restore();
    if (border) rim(p, border);
    return { x: x + fx * iw, y: y + fy * ih, iw, ih };
  }
  function spark(x: number, y: number, radius: number) {
    radius *= min(1,w / 930);
    if (radius < 1) return;
    const grad = g.createRadialGradient(x, y, 0, x, y, radius);
    grad.addColorStop(0, "#fffdea");
    grad.addColorStop(.11, accent);
    grad.addColorStop(.36, accent + "8c");
    grad.addColorStop(1, accent + "00");
    g.fillStyle = grad;
    g.fillRect(x - radius, y - radius, radius * 2, radius * 2);
    fill([x - radius * 1.7, y + 8, x, y - 2, x + radius * 1.3, y - 6, x, y + 3], paper);
  }
  // Short, high-contrast strokes radiate from the point of contact. Their
  // tips fly out after the hold while the core dies away.
  function strike(x: number, y: number, size: number, release: number) {
    if (release >= 1) return;
    g.save();
    g.translate(x, y);
    g.globalAlpha = 1 - release;
    size *= min(1, w / 820);
    for (let i = 0; i < 20; i++) {
      const a = (i + rand(i) * .7) * PI / 10;
      const line = size * (.32 + rand(i + 5) ** 3 + .56 * release);
      const start = size * (.07 + .6 * release);
      const b = 1 + rand(i + 20) * 6;
      g.save();
      g.rotate(a);
      fill([start,0, start+18,-b, line,0, start+12,b], i%4 === 0 ? ink : i%3 ? paper : accent);
      g.restore();
    }
    spark(0, 0, 210);
    g.restore();
  }
  // Hand-inked tapering lines. Keep the centre readable even at full impact.
  function speed(x: number, y: number, power: number) {
    if (power <= 0) return;
    g.save();
    g.translate(x, y);
    g.scale(w / 1600, 1);
    for (let i = 0; i < 120; i++) {
      const angle = rand(i) * 2 * PI, a = cos(angle), b = sin(angle);
      const length = (700 + rand(i + 223) * 550) * (1 - power * .74);
      const width = (i % 9 ? 2.5 : 12) * rand(i + 10);
      fill([a * length, b * length, a * 2000 - b * width, b * 2000 + a * width,
        a * 2000 + b * width, b * 2000 - a * width], i % 7 === 1 ? paper : "#fbefcb9c");
    }
    g.restore();
  }
  function shards(x: number, y: number, p: number, push = 0) {
    if (p <= 0 || p >= 1) return;
    g.save();
    g.translate(x, y);
    g.globalAlpha = min(1, (1 - p) * 3);
    for (let i = 0; i < 45; i++) {
      const angle = i * 2.4, distance = (180 + rand(i + 14) * 1230) * p;
      const dx = (cos(angle) + push) * distance, dy = sin(angle) * distance + 120 * p * p;
      const size = (6 + 62 * rand(i + 47) ** 4) * (.25 + p);
      const a = cos(i + p * 6) * size, b = sin(i + p * 6) * size;
      fill([dx - a,dy - b,dx + .3*b,dy - .3*a,dx + a,dy + b,dx - .1*b,dy + .1*a],
        [ink, ink, paper, accent][i % 4]);
    }
    g.restore();
  }
  function shout(text: string, x: number, y: number, size: number, lean: number) {
    // Spiked manga balloon with a hand-drawn uneven edge, vertical lettering.
    g.save();
    g.translate(x, y);
    g.rotate(lean);
    if (dark) g.scale(-1, 1);
    const p = [], height = (text.length + 1) * size * .52;
    for (let i = 0; i < 64; i++) {
      const a = PI * i / 32, d = i % 2 ? 1 : 1.09 + .28 * rand(i);
      p.push(cos(a) * size * .92 * d, sin(a) * height * d);
    }
    fill(p, shade);
    g.lineWidth = 4;
    g.strokeStyle = dark ? "#ec5575" : "#b78746";
    g.stroke();
    g.font = '900 ' + size + 'px "STKaiti","KaiTi","Noto Serif CJK SC","Songti SC",serif';
    g.fillStyle = textInk;
    g.strokeStyle = textInk;
    g.textAlign = "center";
    g.textBaseline = "middle";
    for (let i = 0; i < text.length; i++) {
      const line = (i - (text.length - 1) / 2) * size * 1.04;
      g.fillText(text[i], 0, line);
      g.lineWidth = .022 * size;
      g.strokeText(text[i], 0, line);
    }
    g.restore();
  }

  // From the prayer / smirk to the eyes. The eye opens on a cut, with
  // both irises locked to the same side of the diagonal throughout the push.
  function stare() {
    const cut = out(0, 170), squeeze = rush(430, 680);
    const k = .52 + .13 * squeeze;
    const left = w < H ? [0,0,w,0,w,H*(k-.08),0,H*(k+.08)]
      : [0,0,w*(k+.11),0,w*(k-.12),H,0,H];
    const right = w < H ? [0,H*(k+.08),w,H*(k-.08),w,H,0,H]
      : [w*(k+.11),0,w,0,w,H,w*(k-.12),H];
    if (time < 370) {
      panel(2, left, 1.08 + .26 * cut, dark ? .58 : .536, .208, .46, .35);
    }
    if (time >= 170) {
      const iris = out(170, 370);
      const lid = w < H ? [0,0,w,0,w,H*iris*(k-.08),0,H*iris*(k+.08)]
        : [0,0,w,0,w,H*iris*.86,0,H*iris*1.14];
      const a = panel(time < 385 ? 11 : 0, lid,
        1.02 + .09*cut + .38*squeeze, dark ? .418 : .546, .518, w < H ? .5 : .24, .49, 14);
      if (time >= 385) spark(a.x, a.y, 55 + 82 * (1-out(390, 605)));
    }
    panel(1, right, 1.19 - .15 * cut, dark ? .481 : .594, .52, .56, .5, 15);
    const shutter = (1 - cut) * .47 * H;
    if (shutter > 0) {
      fill([0,0,w,0,w,shutter*.7,0,shutter*1.2], ink);
      fill([0,H-shutter*.74,w,H-shutter*1.26,w,H,0,H], ink);
    }
  }

  function invoke() {
    const cut = out(550, 815), raise = out(850, 1080);
    const h = H * cut, scroll = H * .68 * rush(1320, 1660);
    const left = h * (1 - .32 * raise) - scroll, right = h * (1 - .55 * raise) - scroll;
    panel(3, [0,-scroll, w,-scroll, w,right, 0,left],
      1.65 - .38 * cut + .16 * r(800, 1450), .52, .273, .52, .44, 15);
    if (raise > 0) {
      panel(10, [0,left, w,right, w,H, 0,H], 1.12 + .2 * r(930, 1460),
        dark ? .535 : .61, dark ? .32 : .479, .5, .53, 15);
    }
    const size = min(dark ? 68 : 74, w * .078);
    shout(call, w * (.17 - (1-cut) * .4), H * .28 - scroll, size, -.1);
    if (raise > 0) shout(answer, w * (.836 + (1-raise) * .45), H * .675 - scroll, size * 1.1, .095);
  }

  // Inked ドン at the foot of the standard. Keep lettering upright on both pages.
  function thud() {
    const scale = min(.98, w / 1460) * (1.29 - .32 * out(1890, 2010));
    g.save();
    g.translate(w*.24, H*.7);
    g.scale(dark ? -scale : scale, scale);
    g.rotate(-.29);
    const strokes = [
      [-220,-182,-130,-143,-152,-82,-41,-26,-88,44,-158,-45,-212,155],
      [-96,-150,-43,-109,-78,-86],
      [-45,-172,10,-139,-26,-108],
      [-36,-77,63,-33,11,15],
      [-39,37,3,71,166,-38,2,150],
      [92,47,133,55,114,94],
      [145,36,181,44,166,78],
      [190,26,244,57,147,139],
    ];
    for (const p of strokes) {
      path(p);
      g.strokeStyle = paper;
      g.lineWidth = 16;
      g.stroke();
    }
    for (const p of strokes) fill(p, ink);
    g.restore();
  }

  function plant() {
    const down = out(1430, 1680), drop = rush(1530, 1890);
    const y = H * (1 - down), hit = 1 - out(1890, 2130);
    const top = [0,y*1.1, w,y*.66, w,H, 0,H];
    const impact = dark ? .796 : .636;
    const fx = .54 + (impact - .54) * drop, fy = .27 + .68 * drop;
    const end = panel(4, top, 1.25 - .19 * down + .32 * drop, fx, fy, .5, .35, 16);
    const x = end.x + (impact-fx)*end.iw, b = end.y + (.95-fy)*end.ih;
    speed(x, b, .22 + .61 * drop);
    const startX = x - end.iw * (dark ? .113 : -.018), startY = b - end.ih * (dark ? .396 : .568);
    const sx = startX + (x - startX) * drop, sy = startY + (b - startY) * drop;
    if (drop > 0) {
      fill([startX-5,startY, sx,sy, startX+6,startY], accent);
      spark(sx, sy, 62 + 65 * drop + (time >= 1890 ? 100 * hit : 0));
    }
    if (time >= 1890) {
      strike(x, b, 300, out(1910, 2100));
      shards(x, b, out(1890, 2300));
      if (time < 1910) {
        fill([0,b+125, x-60,b, x-310,0, x,b-98, w,0, x+115,b, w,b+20, x,b+22], paper);
      }
      thud();
    }
  }
  // Track the weapon, starting at the shaft and overtaking the point.
  function pursuit() {
    const pan = rush(2030, 2570), stride = r(2030, 2600);
    const y = .48 * H, opening = out(2030, 2220);
    const a = y * (1 - opening);
    const edge = [0,a*1.22, w,a*.78, w,H-a*1.22, 0,H-a*.78];
    const tip = panel(5, edge, 1.04 + .48 * stride + .9 * pan, dark ? .36 : .608,
      dark ? .364 : .411, .22 + .55 * stride, .56, 16);
    for (let i = 0; i < 60; i++) {
      const x = ((rand(i) + 12 - stride * (2 + rand(i + 9))) % 1) * w;
      const b = rand(i + 15) * H;
      const h = 1 + (i % 11 === 0 ? 7 : 1) * rand(i + 5);
      fill([x,b, x-w*.28,b+12, x-w*.2,b+7-h], i%3 ? "#fff4d580" : paper);
    }
    spark(tip.x, tip.y, 82 * stride + 115 * pan);
  }

  // Freeze at first contact, break the diagonal gutter and physically squeeze
  // the defender's panel into the margin. The colour splash is behind the cut.
  function collide() {
    const hold = out(2530, 2640);
    // The defender wins back some ground before the last shove. Avenger
    // lunges on contact, Ruler builds pressure behind the shield.
    const drive = dark ? .72 * out(2700, 2930) : .56 * r(2700, 3070);
    const pressure = drive - (dark ? .47 : .31) * out(3130, 3340) + .75 * rush(3410, 3610);
    const recoil = out(2860, 3070);
    const crack = rush(3540, 3900);
    // On narrow pages the impact travels down the page. Keep the defender
    // and their reaction in two wide panels instead of a thin vertical sliver.
    const seam = (portrait ? H : w) * (.03 + .29 * hold + .22 * pressure + .57 * crack);
    const bottom = H * (1 - (portrait ? .12 : .35) * recoil);
    const defend = portrait ? [0,seam-H*.08, w,seam-H*.02, w,bottom, 0,bottom]
      : [seam-w*.13,0, w,0, w,bottom, seam-w*.03,bottom];
    panel(6, defend,
      1.01 + .1 * pressure, dark ? .502 : .583, .295, .55, .4, 18);
    if (recoil > 0) {
      const a = H * (1 - recoil * (portrait ? .32 : .54));
      const reaction = portrait ? [0,a+.09*H, w,a, w,H, 0,H] : [seam,a+.19*H, w,a, w,H, seam,H];
      panel(7, reaction,
        1.27 + .54 * out(3040, 3670), dark ? .51 : .63, dark ? .495 : .337, .54, .56, 17);
    }
    // Jagged spine erodes as the winning force drives through the page.
    const tear = [0,0];
    for (let i = 0; i <= 24; i++) {
      const tooth = rand(i) * (.016 + .09 * pressure);
      const shift = i / 24 * .19 - .12 + tooth;
      if (portrait) tear.push(i * w / 24, seam + H * shift * .56);
      else tear.push(seam + w * shift, i * H / 24);
    }
    if (portrait) tear.push(w,0);
    else tear.push(0,H);
    panel(8, tear, (portrait ? 1.36 : 1.42) - .36 * pressure,
      dark ? .498 : .76, dark ? .407 : .5, portrait ? .5 : .86, portrait ? .88 : .5, 14);
    const x = tear[26], y = tear[27];
    g.beginPath();
    g.moveTo(tear[2], tear[3]);
    for (let i = 4; i < tear.length - 2; i += 2) g.lineTo(tear[i], tear[i+1]);
    g.strokeStyle = accent;
    g.lineWidth = 1 + 4 * pressure;
    g.stroke();
    const counter = out(3130, 3200) * (1 - r(3200, 3400));
    spark(x, y, 24 + 110 * (1-out(2620, 2930)) + 104 * counter + 125 * crack);
    if (time >= 2620) strike(x, y, 280, out(2630, 2870));
    speed(x, y, .74 * (1-out(2610, 2860)) + .44 * counter + .75 * crack);
    shards(x, y, r(2530, 3610) ** .62, .53);
  }

  function breakThrough() {
    const burst = out(3740, 4160), pull = out(3990, 4970);
    const center = w * (portrait ? .5 : .675);
    const originY = H * (portrait ? .67 : .5);
    const focus = dark ? .752 : .825;
    if (burst < 1) {
      // A radial tear, with irregular slivers of the broken panel left between rays.
      const p: number[] = [];
      for (let i = 0; i < 80; i++) {
        const a = PI * i / 40;
        const radius = burst * (i % 2 ? .16 + rand(i)*.67 : 1.6) + burst ** 6;
        p.push(center + w * radius * cos(a), originY + H * radius * sin(a));
      }
      g.save();
      path(p);
      g.clip();
    }
    // Pull back to the city beneath the winning standard. Match the slanted
    // cut of the phone home screen as the real workspace fades back in.
    const cut = portrait ? out(3970, 4710) * H * .66 : 0;
    const field = cut ? [0,cut, w,cut*.94, w,H, 0,H] : box(w);
    panel(9, field, 1.28 - .28 * pull, focus - (portrait ? .22 * pull : 0),
      dark ? .24 : .49, center/w, .5);
    if (cut) {
      panel(dark ? 2 : 3, [0,0, w,0, w,cut*.94, 0,cut],
        1.22 - .22 * pull, dark ? .59 : .52, .23, .5, .24, 12);
    }
    if (burst < 1) g.restore();
    shards(center, originY, out(3650, 4700), .44);
    speed(center, originY, .88 * (1-pull));
    strike(center, originY, 370, out(3755, 4010));
  }

  // A single directional kick and a smaller return. Mirror the horizontal
  // motion with the page, or follow the downward seam on a phone.
  function impact(at: number, length: number, zoom: number, vertical: boolean) {
    if (time < at || time >= at + length) return;
    const p = r(at, at + length);
    const push = zoom * (1 - p) ** 2;
    const kick = push * .36 * max(-1, 1 - 4 * p);
    g.translate(w * (vertical ? .5 : .5 + kick), H * (vertical ? .5 + kick : .5));
    g.scale(1 + push, 1 + push);
    g.translate(-w * .5, -H * .5);
  }

  return (position: number) => {
    time = position;
    const scale = g.canvas.height / H;
    w = g.canvas.width / scale;
    portrait = w < H && isMobileViewport();
    g.setTransform(dark ? -scale : scale, 0, 0, scale, dark ? g.canvas.width : 0, 0);
    g.lineJoin = "bevel";
    g.fillStyle = ink;
    g.fillRect(0, 0, w, H);
    impact(1890, 145, .058, true);
    impact(2620, 230, .083, portrait);
    impact(3740, 360, .108, portrait);
    if (time < 815) stare();
    if (time >= 550 && time < 1680) invoke();
    if (time >= 1430 && time < 2220) plant();
    if (time >= 2030 && time < 2640) pursuit();
    if (time >= 2530 && time < 4160) collide();
    if (time >= 3740) breakThrough();
  };
}
