import skyImage from "../../assets/fate/sky.webp";
const tau = Math.PI * 2,
  mod = (v, m) => ((v % m) + m) % m;

export function createWind(film, src, ctx, plane, signal) {
  const host = film.querySelector(".fate-cloth");
  let W = 0,
    H = 0;
  // A short weathered pennant tied to a sword in the landscape.
  // Two fabric strips are projected from a centre line with a travelling twist.
  // The attachment stays fixed; arc-length is conserved along each strip.
  function fieldPennant(t, gust) {
    const { x, y, w, h, scale } = plane;
    if (!scale) return;
    let distant = x + 185 * scale < 6 || w < 850;
    let ox = distant ? 616 : 183,
      oy = distant ? 658 : 677;
    if (x + ox * scale < 4) {
      ox = 827;
      oy = 696;
    }
    if (x + ox * scale < 0 || x + ox * scale > W) return;
    ctx.save();
    ctx.beginPath();
    ctx.rect(0, 0, W, Math.min(H, y + h));
    ctx.clip();
    ctx.translate(x + ox * scale, y + oy * scale);
    let z = scale * (distant ? 0.62 : 1);
    ctx.rotate(2.76 + 0.17 * Math.sin(t * 3));
    ctx.scale(z * (0.49 + 0.24 * gust), z * (0.86 + 0.24 * gust));
    ctx.globalAlpha = distant ? 0.99 : 0.96;
    const beat = 6.2 * t + 0.39 * Math.sin(t * 2.6);
    function strip(len, width, offset, base, angle) {
      let hi = [],
        lo = [],
        shade = [],
        n = 42,
        px = 5,
        py = offset;
      for (let k = 0; k <= n; k++) {
        let s = k / n;
        let pulse = beat - 9.2 * s + base;
        let bend =
          angle +
          Math.sqrt(s) *
            (0.52 * Math.sin(pulse) + 0.19 * Math.sin(1.56 * pulse + 0.3) + 0.16 * Math.sin(2.37 * t - 4 * s)) -
          gust * 0.3 * s;
        if (k) {
          px += (len / n) * Math.cos(bend);
          py += (len / n) * Math.sin(bend);
        }
        let twist = 0.5 + (0.39 + 0.9 * Math.sin(beat * 0.86 - 8 * s + base)) * s;
        let wide = width * (1 - s * 0.38) * Math.cos(twist);
        let top = wide * (1 + 0.1 * Math.sin(pulse));
        let rit = wide * (1 - 0.09 * Math.cos(beat + 12 * s));
        hi.push([px + top * Math.sin(bend), py - top * Math.cos(bend)]);
        lo.push([px - rit * Math.sin(bend), py + rit * Math.cos(bend)]);
        shade.push(0.46 + 0.29 * Math.cos(pulse) + 0.16 * Math.sin(twist * 2) + 0.08 * s);
      }
      const gradient = ctx.createLinearGradient(2, 0, px, 0);
      for (let j = 0; j <= n; j += 2) {
        const a = shade[j];
        gradient.addColorStop(
          Math.max(0, Math.min(1, hi[j][0] / px)),
          "rgb(" + Math.round(57 + 137 * a) + "," + Math.round(6 + 14 * a) + "," + Math.round(12 + 12 * a) + ")",
        );
      }
      ctx.beginPath();
      hi.forEach(([a, b]) => ctx.lineTo(a, b));
      ctx.lineTo(px - len * 0.091, py - 1);
      lo.reverse().forEach(([a, b]) => ctx.lineTo(a, b));
      ctx.closePath();
      ctx.fillStyle = gradient;
      ctx.fill();
      ctx.strokeStyle = "#310e15";
      ctx.lineWidth = 1.2;
      ctx.stroke();
      ctx.beginPath();
      hi.forEach(([a, b]) => ctx.lineTo(a, b));
      ctx.strokeStyle = "#ff994e9c";
      ctx.lineWidth = 1;
      ctx.stroke();
    }
    strip(distant ? 154 : 116, 4, 4, -0.6, 0.13);
    strip(distant ? 240 : 157, distant ? 10 : 8, -2, 0, -0.035);
    ctx.rotate(ox === 827 ? 0.15 : -0.18);
    const fold = ctx.createLinearGradient(-18, 0, 20, 1);
    fold.addColorStop(0, "#430c12");
    fold.addColorStop(0.5, "#6e1117");
    fold.addColorStop(0.94, "#ab271a");
    fold.addColorStop(1, "#ef8136");
    ctx.beginPath();
    ctx.moveTo(-17, -9);
    ctx.lineTo(17, -6);
    ctx.lineTo(17, 5);
    ctx.lineTo(-18, 8);
    ctx.closePath();
    ctx.fillStyle = fold;
    ctx.fill();
    ctx.strokeStyle = "#f67944";
    ctx.lineWidth = 0.8;
    ctx.beginPath();
    ctx.moveTo(1, -8);
    ctx.lineTo(17, -6);
    ctx.lineTo(18, 1);
    ctx.stroke();
    ctx.restore();
  }

  // Archer • wind across the hill. All coordinates use the painting's 1672×941 frame.
  // Separate textured sheets, sewn at the waist. The rear lining extends under the
  // front hem so the two surfaces can part without opening a seam through the torso.
  const coat = (() => {
    const plate = document.createElement("canvas"),
      surface = document.createElement("canvas");
    host.replaceChildren(plate, surface);
    let glContext;
    const X = 944,
      Y = 0,
      W = 728,
      H = 700;
    const sin = Math.sin,
      cos = Math.cos,
      min = Math.min,
      max = Math.max;
    const sat = (n) => max(0, min(1, n)),
      ease = (n) => {
        n = sat(n);
        return n * n * (3 - 2 * n);
      };
    const bg = new Image();
    let ready = false,
      loading = false,
      paint = null,
      last = null,
      sub = 0,
      panels = [],
      lost = false;
    const top =
      "M1249 315 C1267 304 1287 282 1317 285 C1333 285 1334 303 1369 294 C1406 262 1423 264 1455 262 C1472 260 1497 236 1509 217 C1512 187 1531 166 1557 140 C1589 109 1635 95 1672 89";
    const rear =
      top +
      " L1672 380 Q1605 356 1562 386 L1547 402 L1540 403 L1534 412 L1512 418 L1484 428 Q1432 447 1344 424 Q1297 414 1251 412 L1250 359 Z";
    const tail =
      "M1420 435 Q1516 439 1552 403 L1572 399 L1636 394 L1661 400 L1637 399 L1650 408 L1653 413 L1672 418 L1672 430 Q1639 416 1618 421 L1608 426 L1584 429 L1593 424 L1600 421 L1578 423 Q1558 426 1545 441 L1564 441 L1543 442 L1534 447 L1515 448 L1518 452 L1528 452 L1518 456 L1512 470 L1473 479 Z";
    const lining =
      "M1207 441 L1326 478 L1429 498 L1451 533 L1459 540 Q1509 548 1527 568 L1548 582 L1558 596 Q1548 587 1529 574 Q1505 560 1477 564 L1454 563 L1462 566 L1446 570 L1425 566 L1437 574 Q1404 571 1387 579 L1373 586 L1354 585 L1332 566 L1290 547 L1280 545 L1288 550 L1262 548 L1251 535 L1231 526 L1237 531 L1220 524 L1217 497 Z";
    const front =
      "M1100 326 C1132 356 1150 375 1181 397 C1218 419 1249 405 1293 414 C1351 427 1399 411 1466 446 Q1505 482 1525 481 L1513 472 L1533 482 L1560 484 C1592 480 1605 455 1651 473 L1659 480 L1640 477 L1652 475 Q1610 462 1580 482 Q1625 471 1644 484 L1672 494 L1672 555 L1657 551 L1629 554 L1638 563 L1655 575 Q1621 554 1597 544 Q1576 539 1555 537 L1525 525 Q1464 515 1429 538 C1406 551 1379 569 1371 593 Q1369 602 1385 610 L1360 599 L1349 582 L1337 578 L1325 562 Q1317 514 1265 477 C1240 460 1199 457 1149 412 Q1113 381 1100 326 Z";
    const left =
      "M1057 477 L1079 438 Q1100 410 1129 408 L1115 440 L1097 458 L1085 473 L1076 494 L1065 532 L1059 579 L1049 589 L1044 591 L1046 581 L1030 579 L1026 585 Q1008 598 1014 627 C999 611 1013 565 1026 541 L1040 511 Z";
    const inside =
      "M1111 497 L1131 470 L1145 451 L1137 490 L1137 515 L1141 529 L1138 532 L1143 563 L1151 588 L1139 571 L1124 569 L1119 560 L1111 557 L1104 555 Z";
    function layer(w, h) {
      const c = document.createElement("canvas");
      c.width = w;
      c.height = h;
      return c;
    }
    // Ink outlines and the normally occluded folds on the underside.
    const pieces = [
      { id: "left", d: left, box: [988, 400, 1134, 638], step: 12 },
      { id: "inside", d: inside, box: [1094, 440, 1165, 604], step: 10 },
      {
        id: "lining",
        d: lining,
        box: [1200, 396, 1574, 612],
        step: 15,
        fill: "M1220 463 Q1290 389 1387 448 Q1404 476 1449 531 L1411 566 L1320 540 L1240 511Z",
      },
      {
        id: "tail",
        d: tail,
        box: [1408, 352, 1672, 486],
        step: 12,
        fill: "M1417 428 Q1447 401 1507 423 L1490 455 L1432 456 Z",
      },
      {
        id: "back",
        d: rear,
        box: [1242, 80, 1672, 510],
        step: 16,
        fill: "M1250 358 Q1366 421 1479 396 L1484 431 Q1403 467 1366 477 Q1311 461 1251 435 Z",
      },
      { id: "face", d: front, box: [1094, 318, 1672, 624], step: 14 },
    ];
    function texture(p) {
      const [x, y, r, b] = p.box,
        w = r - x,
        h = b - y,
        c = layer(w, h),
        g = c.getContext("2d");
      g.translate(-x, -y);
      if (p.fill) {
        const grad = g.createLinearGradient(x, y, x, b);
        grad.addColorStop(0, "#240e11");
        grad.addColorStop(0.76, "#421014");
        grad.addColorStop(1, "#280a0f");
        g.fillStyle = grad;
        g.fill(new Path2D(p.fill));
      }
      const outline = new Path2D(p.d);
      g.save();
      g.clip(outline);
      g.drawImage(src, 0, 0);
      g.restore();
      g.strokeStyle = p.id === "back" ? "#601b1580" : "#340b10ac";
      g.lineWidth = 1.3;
      g.stroke(outline);
      if (p.id === "back") {
        g.strokeStyle = "#ff873cb3";
        g.lineWidth = 1.75;
        g.stroke(new Path2D(top));
      }
      if (p.id === "back") {
        // A soft transition into the stationary section at the elbow.
        g.resetTransform();
        let falloff = g.createLinearGradient(1251 - x, 0, 1276 - x, 0);
        falloff.addColorStop(0, "#0000");
        falloff.addColorStop(1, "#000");
        g.globalCompositeOperation = "destination-in";
        g.fillStyle = falloff;
        g.fillRect(0, 0, w, h);
      }
      return c;
    }
    function cleanPlate() {
      plate.width = W;
      plate.height = H;
      const c = plate.getContext("2d");
      c.translate(-X, -Y);
      // Only the sky behind free cloth is uncovered. Feather it into the original
      // clouds, leaving the horizon, swords, silhouette and both legs untouched.
      c.fillStyle = "white";
      c.save();
      c.clip(
        new Path2D(
          "M1252 0 H1710 V631 L1520 594 L1433 614 L1395 615 L1337 617 L1245 584 L1224 516 L1219 476 L1252 468Z",
        ),
      );
      const cloud = new Path2D(
        "M1252 299 Q1280 255 1351 238 Q1437 210 1498 120 Q1543 32 1730 18 L1730 588 L1568 606 L1470 586 L1384 615 L1332 593 L1192 539 L1189 305Z",
      );
      c.shadowColor = "#fff";
      c.shadowBlur = 48;
      for (let n = 0; n < 3; n++) c.fill(cloud);
      c.restore();
      c.save();
      c.clip(
        new Path2D(
          "M996 473 L1083 447 L1072 503 L1060 548 L1059 593 L1028 638 L984 634Z M1105 547 L1117 503 L1147 454 L1150 528 L1167 606 L1118 595 L1105 564Z",
        ),
      );
      c.shadowColor = "#fff";
      c.shadowBlur = 10;
      c.fill(new Path2D("M1058 473 L1080 451 L1071 516 L1062 580 L1010 632 L1002 601 L1014 547Z"));
      c.fill(new Path2D("M1107 544 L1123 494 L1140 472 L1142 535 L1150 588 L1141 571 L1123 570 L1105 555Z"));
      c.restore();
      c.save();
      c.resetTransform();
      c.globalCompositeOperation = "source-in";
      c.drawImage(bg, 0, 0);
      c.restore();
      c.globalCompositeOperation = "source-over";
      // A piece of the original yoke remains behind the arm and both flying layers.
      c.fillStyle = "#330e10";
      c.fill(new Path2D("M1222 371 L1298 385 L1314 418 L1306 490 L1269 490 L1222 472Z"));
      c.save();
      c.clip(new Path2D("M1170 371 L1277 357 L1279 471 L1249 456 L1221 452 L1197 441 L1173 418Z"));
      c.drawImage(src, 0, 0);
      c.restore();
    }
    // Independent laminae with a rest profile in depth, structural & shear links.
    function mesh(p) {
      const [x0, y0, x1, y1] = p.box,
        cols = Math.ceil((x1 - x0) / p.step),
        rows = Math.ceil((y1 - y0) / p.step);
      const stride = cols + 1,
        points = [],
        links = [],
        inds = [];
      const a = p.id,
        short = a === "left" || a === "inside";
      function join(i, j, k) {
        let A = points[i],
          B = points[j];
        if (A.m + B.m === 0) return;
        const l = Math.hypot(A.x - B.x, A.y - B.y, A.z - B.z);
        links.push({ A, B, l2: l * l, k: k / (A.m + B.m) });
      }
      for (let j = 0; j <= rows; j++)
        for (let i = 0; i <= cols; i++) {
          const u = i / cols,
            v = j / rows,
            x = x0 + (x1 - x0) * u,
            y = y0 + (y1 - y0) * v;
          let z = 0,
            m = 0,
            loft = 0,
            slip = 0,
            delay = 0,
            twist = 0;
          let d = Math.hypot(max(0, x - 1165), (y - 371) * 0.87);
          if (short) {
            d = (y - 422) * 1.32;
            m =
              a === "left"
                ? ease((y - 470) / 125) * ease((1065 - x) / 43)
                : ease((y - 470) / 108) * ease((x - 1106) / 26);
            delay = a === "left" ? 1.28 : 2.44;
            loft = 16;
            slip = 19;
            twist = 0;
          } else {
            const q = (y - 390) * 0.028 + (x - 1260) * 0.002;
            z = (a === "back" ? 25 : 14) * sin(q) * sin(0.6 + u * 3.1) + sin(2 * q + 0.7) * 7;
            if (a === "back") {
              m = ease((x - 1250) / 130);
              delay = -0.24;
              loft = 18 + 30 * u;
              slip = 20;
              twist = (v - 0.63) * 1.1;
            } else if (a === "face") {
              m = ease((x - 1168) / 166);
              delay = 0.46;
              loft = 18 + 31 * u;
              slip = 16 + 26 * ease((y - 466) / 120);
              twist = (v - 0.43) * 1.4;
            } else if (a === "tail") {
              m = 0.35 + 0.65 * ease(u);
              delay = -0.66;
              loft = 43 + 13 * u;
              slip = 23;
              twist = v - 0.5;
            } else {
              m = ease((x - 1225) / 136);
              delay = 1.01;
              loft = 28 + 19 * u;
              slip = 22;
              twist = v - 0.5;
            }
          }
          const n = points.length;
          points.push({ x, y, z, ox: x, oy: y, oz: z, px: x, py: y, pz: z, u, v, m, loft, slip, d, delay, twist });
          if (i) join(n, n - 1, 0.82);
          if (j) join(n, n - stride, 0.77);
          if (i > 1) join(n, n - 2, 0.26);
          if (j > 1) join(n, n - 2 * stride, 0.22);
          if (i && j) {
            join(n, n - stride - 1, 0.31);
            join(n - 1, n - stride, 0.31);
            inds.push(n - stride - 1, n - 1, n, n, n - stride, n - stride - 1);
          }
        }
      const attrs = new Float32Array(points.length * 5);
      points.forEach((a, i) => {
        attrs[5 * i + 2] = a.u;
        attrs[5 * i + 3] = a.v;
      });
      return { ...p, short, stride, points, links, attrs, indices: new Uint16Array(inds), tex: texture(p) };
    }
    function solve(p, t, gust) {
      // Advect wind along the fabric. Low-frequency gusts lift the surface and
      // higher-frequency pressure waves run out through the loose ends.
      const shift = t * 5.87 + 0.52 * sin(1.81 * t) + 0.24 * sin(t * 3.26);
      const strong = 0.86 + 0.55 * gust;
      for (const v of p.points) {
        if (!v.m) continue;
        const { ox: x, oy: y, oz: z, m, loft, slip, twist, d, delay } = v;
        const q = shift - 0.0158 * d - delay + twist * 0.86;
        const ripple = t * 10.9 - d * 0.031 - delay * 1.73 + twist;
        const a = sin(q),
          b = sin(ripple),
          roll = cos(q);
        const billow = a * 0.79 + 0.28 * b + 0.28 * sin(0.57 * q - 0.7 * t);
        const windLift = strong * billow - 0.94 * gust + 0.1;
        const edge = ease((y - 453) / 121);
        let dy = loft * windLift + twist * 15 * roll;
        let dx = slip * (0.42 * roll - 0.4 * billow - gust * 0.26 + 0.14 * cos(ripple));
        let dz =
          loft * (0.85 * roll + 0.28 * cos(ripple) + 0.5 * twist * a) +
          (p.short ? 0 : (42 + 105 * gust) * ease((d - 65) / 315));
        if (p.short) {
          dx = slip * ((p.id === "left" ? -1 : 0.42) * (0.23 + gust * 0.74) + 0.85 * a + 0.28 * b);
          dz += ease((y - 463) / 122) * (28 + 85 * gust);
          dy = loft * (0.86 * roll - 1.37 * gust - 0.25);
        } else {
          dx += edge * (7 - 6 * a + 8 * gust);
          dy -= edge * (11 + 16 * gust);
          if (p.id === "back") dy *= 0.78 + 0.22 * ease((y - 80) / 120);
        }
        // Verlet integration with drag, a pressure-restoring force, and gravity.
        const vx = (v.x - v.px) * 0.71,
          vy = (v.y - v.py) * 0.71,
          vz = (v.z - v.pz) * 0.71;
        v.px = v.x;
        v.py = v.y;
        v.pz = v.z;
        v.x += vx + 0.19 * (x + m * dx - v.x);
        v.y += vy + 0.19 * (y + m * dy - v.y) + 0.35 * m;
        v.z += vz + 0.19 * (z + m * dz - v.z);
      }
      for (let pass = 0; pass < 3; pass++) {
        for (const link of p.links) {
          const { A, B, l2, k } = link;
          let x = B.x - A.x,
            y = B.y - A.y,
            z = B.z - A.z;
          const r = x * x + y * y + z * z;
          const f = (k * (r - l2)) / (r + l2);
          x *= f;
          y *= f;
          z *= f;
          A.x += A.m * x;
          A.y += A.m * y;
          A.z += A.m * z;
          B.x -= B.m * x;
          B.y -= B.m * y;
          B.z -= B.m * z;
        }
      }
    }
    function project(p) {
      const { points: P, attrs, stride: s } = p;
      for (let i = 0; i < P.length; i++) {
        const v = P[i],
          x = v.ox,
          y = v.oy,
          z = v.z - v.oz;
        const lens = 1350 / (1350 - z),
          end = ease((x - 1510) / 162);
        const xx = 1150 + (v.x - 1150) * lens;
        attrs[5 * i] = (1 - end) * xx + end * (x + 0.3) - X;
        attrs[5 * i + 1] = 365 + (v.y - 365) * lens - Y;
        // Light the weave by the change in the normal, preserving the original
        // painted folds at rest. The same cloth is used on the CPU renderer.
        let l = i % s === 0 ? i : i - 1,
          r = (i + 1) % s === 0 ? i : i + 1;
        const a = P[l],
          b = P[r],
          c = P[i - s] || v,
          e = P[i + s] || v;
        let dzx = (b.z - b.oz - a.z + a.oz) / (b.ox - a.ox);
        let dzy = (e.z - e.oz - c.z + c.oz) / (e.oy - c.oy);
        attrs[5 * i + 4] = max(0.73, min(1.33, 1 + v.m * (0.025 + 0.24 * dzx - 0.25 * dzy + z * 0.0015)));
      }
    }

    function webGL(canvas) {
      const gl = canvas.getContext("webgl", {
        alpha: true,
        antialias: false,
        premultipliedAlpha: true,
        depth: false,
        stencil: false,
        preserveDrawingBuffer: false,
      });
      if (!gl) return null;
      glContext = gl;
      const prog = gl.createProgram();
      function add(type, code) {
        const s = gl.createShader(type);
        gl.shaderSource(s, code);
        gl.compileShader(s);
        if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s));
        gl.attachShader(prog, s);
        gl.deleteShader(s);
      }
      add(
        gl.VERTEX_SHADER,
        `precision mediump float;
   attribute vec2 xy;
   attribute vec2 uv;
   attribute float l;
   varying vec2 tex;
   varying float light;
   void main(){
    tex=uv;light=l;
    gl_Position=vec4(xy.x/364.0-1.0,1.0-xy.y/350.0,0.0,1.0);
   }`,
      );
      add(
        gl.FRAGMENT_SHADER,
        `precision mediump float;
   varying vec2 tex;
   varying float light;
   uniform sampler2D ink;
   void main(){
    vec4 p=texture2D(ink,tex);
    gl_FragColor=vec4(min(p.rgb*light,vec3(p.a)),p.a);
   }`,
      );
      gl.linkProgram(prog);
      if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) return null;
      gl.useProgram(prog);
      gl.viewport(0, 0, W, H);
      gl.enable(gl.BLEND);
      gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
      gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, true);
      const loc = ["xy", "uv", "l"].map((k) => gl.getAttribLocation(prog, k));
      loc.forEach((n) => gl.enableVertexAttribArray(n));
      for (const p of panels) {
        p.map = gl.createTexture();
        gl.bindTexture(gl.TEXTURE_2D, p.map);
        for (const k of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T])
          gl.texParameteri(gl.TEXTURE_2D, k, gl.CLAMP_TO_EDGE);
        for (const k of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER])
          gl.texParameteri(gl.TEXTURE_2D, k, gl.LINEAR);
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, p.tex);
        p.vbo = gl.createBuffer();
        p.ibo = gl.createBuffer();
        gl.bindBuffer(gl.ARRAY_BUFFER, p.vbo);
        gl.bufferData(gl.ARRAY_BUFFER, p.attrs.byteLength, gl.DYNAMIC_DRAW);
        gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, p.ibo);
        gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, p.indices, gl.STATIC_DRAW);
      }
      return () => {
        gl.clear(gl.COLOR_BUFFER_BIT);
        for (const p of panels) {
          gl.bindTexture(gl.TEXTURE_2D, p.map);
          gl.bindBuffer(gl.ARRAY_BUFFER, p.vbo);
          gl.bufferSubData(gl.ARRAY_BUFFER, 0, p.attrs);
          gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, p.ibo);
          gl.vertexAttribPointer(loc[0], 2, gl.FLOAT, false, 20, 0);
          gl.vertexAttribPointer(loc[1], 2, gl.FLOAT, false, 20, 8);
          gl.vertexAttribPointer(loc[2], 1, gl.FLOAT, false, 20, 16);
          gl.drawElements(gl.TRIANGLES, p.indices.length, gl.UNSIGNED_SHORT, 0);
        }
      };
    }
    // Some embedded browsers disable WebGL. Keep the full 3D simulation and
    // rasterise the same triangles in a tightly bounded software framebuffer.
    function software(canvas) {
      const g = canvas.getContext("2d"),
        frame = g.createImageData(W, H),
        out = frame.data;
      for (const p of panels) {
        const w = p.tex.width,
          h = p.tex.height;
        p.pixels = p.tex.getContext("2d").getImageData(0, 0, w, h).data;
        // Discard empty texture cells once. A two-texel gutter protects filtering.
        const list = [],
          v = p.attrs;
        for (let k = 0; k < p.indices.length; k += 6) {
          const a = p.indices[k] * 5,
            b = p.indices[k + 2] * 5;
          const x0 = max(0, Math.floor(v[a + 2] * w) - 2),
            x1 = min(w, Math.ceil(v[b + 2] * w) + 2);
          const y0 = max(0, Math.floor(v[a + 3] * h) - 2),
            y1 = min(h, Math.ceil(v[b + 3] * h) + 2);
          let used = false;
          for (let y = y0; y < y1 && !used; y++)
            for (let x = x0; x < x1; x++) {
              if (p.pixels[(y * w + x) * 4 + 3]) {
                used = true;
                break;
              }
            }
          if (used) list.push(...p.indices.subarray(k, k + 6));
        }
        p.visible = new Uint16Array(list);
      }
      return () => {
        out.fill(0);
        for (const p of panels) {
          const v = p.attrs,
            idx = p.visible,
            data = p.pixels,
            tw = p.tex.width,
            th = p.tex.height;
          for (let k = 0; k < idx.length; k += 3) {
            const a = idx[k] * 5,
              b = idx[k + 1] * 5,
              c = idx[k + 2] * 5;
            const x = v[a],
              y = v[a + 1],
              bx = v[b] - x,
              by = v[b + 1] - y,
              cx = v[c] - x,
              cy = v[c + 1] - y;
            const det = bx * cy - by * cx;
            if (Math.abs(det) < 0.002) continue;
            const x0 = max(0, Math.floor(x + min(0, bx, cx))),
              x1 = min(W, Math.ceil(x + max(0, bx, cx)));
            const y0 = max(0, Math.floor(y + min(0, by, cy))),
              y1 = min(H, Math.ceil(y + max(0, by, cy)));
            const ux = v[a + 2],
              uy = v[a + 3],
              l = v[a + 4],
              ub = v[b + 2] - ux,
              uc = v[c + 2] - ux,
              vb = v[b + 3] - uy,
              vc = v[c + 3] - uy;
            for (let j = y0; j < y1; j++) {
              let s = ((x0 + 0.5 - x) * cy - (j + 0.5 - y) * cx) / det,
                t = ((j + 0.5 - y) * bx - (x0 + 0.5 - x) * by) / det;
              for (let i = x0; i < x1; i++, s += cy / det, t -= by / det) {
                if (s < -0.00001 || t < -0.00001 || s + t > 1.00001) continue;
                let u = max(0, min(tw - 1.001, (ux + ub * s + uc * t) * tw - 0.5)),
                  w = max(0, min(th - 1.001, (uy + vb * s + vc * t) * th - 0.5));
                const row = w | 0,
                  col = u | 0,
                  q = 4 * (row * tw + col),
                  r = q + tw * 4;
                u -= col;
                w -= row;
                const f0 = (1 - u) * (1 - w),
                  f1 = u * (1 - w),
                  f2 = w * (1 - u),
                  f3 = u * w;
                const alpha = data[q + 3] * f0 + data[q + 7] * f1 + data[r + 3] * f2 + data[r + 7] * f3;
                if (alpha < 2) continue;
                const dst = 4 * (j * W + i),
                  shade = l + (v[b + 4] - l) * s + (v[c + 4] - l) * t;
                const over = out[dst + 3] * (1 - alpha / 255),
                  total = alpha + over;
                for (let h = 0; h < 3; h++)
                  out[dst + h] =
                    ((data[q + h] * f0 + data[q + 4 + h] * f1 + data[r + h] * f2 + data[r + 4 + h] * f3) *
                      shade *
                      alpha +
                      out[dst + h] * over) /
                    total;
                out[dst + 3] = total;
              }
            }
          }
        }
        g.putImageData(frame, 0, 0);
      };
    }
    function setRenderer() {
      surface.width = W;
      surface.height = H;
      try {
        paint = webGL(surface);
      } catch {
        paint = null;
      }
      if (!paint) {
        const cpu = layer(W, H);
        surface.replaceWith(cpu);
        paint = software(cpu);
      } else {
        surface.addEventListener(
          "webglcontextlost",
          (e) => {
            e.preventDefault();
            lost = true;
            host.hidden = true;
          },
          { signal },
        );
        surface.addEventListener(
          "webglcontextrestored",
          () => {
            paint = webGL(surface);
            lost = false;
          },
          { signal },
        );
      }
    }
    function layout() {
      if (signal.aborted) return;
      const art = src,
        cs = getComputedStyle(art);
      Object.assign(host.style, {
        left: art.offsetLeft + "px",
        top: art.offsetTop + "px",
        width: art.clientWidth + "px",
        height: art.clientHeight + "px",
        maskImage: cs.maskImage,
        maskComposite: cs.maskComposite,
      });
      const { x, y, scale } = plane;
      for (const el of host.children) {
        Object.assign(el.style, {
          left: x + X * scale - art.offsetLeft + "px",
          top: y + Y * scale - art.offsetTop + "px",
          width: W * scale + "px",
          height: H * scale + "px",
        });
      }
    }
    async function setup() {
      if (loading) return;
      loading = true;
      bg.src = skyImage;
      await Promise.all([src.decode(), bg.decode()]);
      if (signal.aborted) return;
      cleanPlate();
      panels = pieces.map(mesh);
      setRenderer();
      ready = true;
      layout();
    }
    function render(t) {
      if (!ready) {
        if (!loading)
          setup().catch((error) => {
            if (signal.aborted) return;
            console.warn("Fate cloth unavailable", error);
            host.hidden = true;
          });
        return;
      }
      if (lost) return;
      if (last === null || Math.abs(t - last) > 0.5) {
        sub = 0.23;
      } else sub += Math.max(0, t - last);
      last = t;
      while (sub >= 1 / 60) {
        const now = t - sub + 1 / 60,
          pressure = windForce(now);
        for (const p of panels) solve(p, now, pressure);
        sub -= 1 / 60;
      }
      for (const p of panels) project(p);
      paint();
      host.hidden = false;
    }
    signal.addEventListener(
      "abort",
      () => {
        host.hidden = true;
        host.replaceChildren();
        glContext?.getExtension("WEBGL_lose_context")?.loseContext();
        panels = [];
        paint = null;
      },
      { once: true },
    );
    return { render, layout };
  })();
  function windForce(t) {
    return Math.pow(0.5 + 0.5 * Math.sin(t * 1.72 + Math.sin(0.42 * t)), 3);
  }

  // Perspective wind tunnel. Distant cinders are born in front of Archer.
  // Both ends of each short trail are projected at different depths.
  function approaching(t, pressure) {
    const s = plane.scale,
      h = 941 * s,
      w = 1672 * s,
      ox = plane.x,
      oy = plane.y;
    if (!s) return;
    const still = film.parentElement.classList.contains("fate-gallery");
    const cx = ox + 1138 * s,
      cy = oy + 362 * s;
    const step = 5.8 * t + 0.57 * Math.sin(1.64 * t);

    if (!still) {
      const bob =
        Math.sin(step * 2 + 0.19) * 0.0024 + Math.sin(step) * 0.0007 + pressure * 0.003 * Math.sin(t * 14);
      const slip = 0.0028 * Math.cos(step) + pressure * 0.0017 * Math.sin(t * 16.7);
      film.style.transform =
        "translate3d(" +
        W * slip +
        "px," +
        h * bob +
        "px,0) scale(" +
        (1.022 + 0.012 * Math.sin(0.88 * t) + 0.004 * Math.sin(step - 0.53)) +
        ")";
    } else film.style.transform = "";
    fieldPennant(t, pressure);
    ctx.save();
    ctx.beginPath();
    ctx.rect(ox, oy, w, h);
    ctx.clip();
    const age = 0.45 * t - 0.185 * Math.cos(t * 1.72 + Math.sin(0.42 * t));
    const count = W < 650 ? 119 : 195;
    for (let k = 0; k < count; k++) {
      const a = mod(0.618033 * k, 1) * tau;
      const f = mod(k * 0.761 + age * (0.77 + mod(k * 0.345, 1) * 0.61), 1);
      const z = 1.1 - f,
        b = 0.115 + 0.46 * mod(13.237 * k, 1);
      const dx = Math.cos(a) * b,
        dy = Math.sin(a) * b * 0.73;
      const far = 1 / (z + 0.016 + 0.028 * pressure),
        near = 1 / z;
      const x = cx + h * dx * near,
        y = cy + h * dy * near;
      if (x < 0 || x > W || y < 0 || y > H) continue;
      const tailX = cx + h * dx * far,
        tailY = cy + h * dy * far;
      const fire = k % 4 === 1 || k % 5 === 0,
        falloff = Math.min(1, f * 7, (1 - f) * 12);
      const intensity = (0.48 + 0.52 * pressure) * falloff * (x < W * 0.4 ? 0.28 : 1);
      const size = Math.min(5, s * (0.36 + mod(1.33 * k, 1) * 0.61) * near);
      ctx.save();
      ctx.translate(x, y);
      const length = Math.hypot(x - tailX, y - tailY);
      ctx.rotate(Math.atan2(y - tailY, x - tailX));
      if (k % 7 === 0) {
        ctx.rotate(t * 5 + k);
        ctx.scale(size * 1.9, size * 1.5 * Math.sin(t * 7 + k));
        ctx.globalAlpha = intensity * 0.93;
        ctx.fillStyle = fire ? "#ff9a45" : "#261820";
        ctx.beginPath();
        ctx.moveTo(-1.6, -0.35);
        ctx.lineTo(0.75, -0.69);
        ctx.lineTo(1.64, 0.47);
        ctx.lineTo(-0.3, 0.75);
        ctx.fill();
      } else {
        const len = Math.max(3, length * (fire ? 1.22 : 2.81));
        const g = ctx.createLinearGradient(-len, 0, 0, 0);
        g.addColorStop(0, "#ff932200");
        g.addColorStop(0.83, fire ? "#fa531a" : "#ffbb88");
        g.addColorStop(1, "#fff0cb");
        ctx.globalAlpha = intensity * (fire ? 0.99 : 0.32);
        ctx.fillStyle = g;
        if (fire) {
          ctx.shadowColor = "#fe5004";
          ctx.shadowBlur = 4 + size * 2;
        }
        ctx.beginPath();
        ctx.moveTo(-len, 0);
        ctx.lineTo(0, -size * 0.65);
        ctx.lineTo(size, 0);
        ctx.lineTo(0, size * 0.65);
        ctx.fill();
      }
      ctx.restore();
    }
    // A brief reflexive squint as a gust arrives. Only the painting is shaded.
    const pinch = Math.pow(pressure, 4);
    for (const dir of [-1, 1]) {
      const edge = dir < 0 ? Math.max(0, oy) : Math.min(H, oy + h);
      const shade = ctx.createLinearGradient(0, edge, 0, edge - dir * h * (0.105 + 0.34 * pinch));
      shade.addColorStop(0, "#0c080f");
      shade.addColorStop(0.49, "#110b1370");
      shade.addColorStop(1, "#0d060b00");
      ctx.fillStyle = shade;
      ctx.globalAlpha = 0.14 + 0.74 * pinch;
      ctx.fillRect(0, 0, W, H);
    }
    ctx.restore();
  }

  return {
    layout: coat.layout,
    paint(t, width, height) {
      W = width;
      H = height;
      coat.render(t);
      approaching(t, windForce(t));
    },
  };
}
