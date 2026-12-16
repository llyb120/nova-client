import { createLeaves } from "./leaves";

// Local articulated layers. All pivots and masks are in the original 1672 × 941 painting.
type Context = CanvasRenderingContext2D;
type Scene = "gilgamesh" | "assassin";
const { sin, cos } = Math;

function bakeSprite(
  w: number,
  h: number,
  draw: (ctx: Context) => void,
) {
  const off = document.createElement("canvas");
  off.width = w;
  off.height = h;
  const g = off.getContext("2d", { willReadFrequently: true });
  if (g) draw(g);
  return off;
}

function layer(
  ctx: Context,
  art: HTMLImageElement,
  outline: string,
  ox: number,
  oy: number,
  w: number,
  h: number,
) {
  const sprite = bakeSprite(w, h, (g) => {
    g.translate(-ox, -oy);
    g.clip(new Path2D(outline));
    g.drawImage(art, 0, 0);
  });
  return (x: number, y: number, angle: number, lift = 0) => {
    ctx.save();
    ctx.translate(x, y - lift);
    ctx.rotate(angle);
    ctx.translate(-x, -y);
    ctx.drawImage(sprite, ox, oy);
    ctx.restore();
  };
}

function king(ctx: Context, art: HTMLImageElement, eyelids: HTMLImageElement) {
  // The upper breastplate slides over the lower plates, behind the raised arm.
  const cuirass = layer(ctx, art,
    "M1036 470 L1048 421 Q1090 424 1125 452 L1161 438 L1177 439 L1207 449 Q1226 424 1262 414 L1276 440 L1318 418 L1304 469 L1311 551 L1350 553 L1377 657 L1360 687 Q1285 623 1217 597 L1198 566 L1180 533 L1195 600 Q1067 633 991 727 Q975 710 975 668 L1009 580 Q1044 539 1036 470Z",
    972, 412, 408, 318);
  const shoulder = layer(ctx, art,
    "M1303 506 Q1306 432 1395 358 L1423 365 Q1465 344 1502 347 L1598 334 L1621 362 Q1637 402 1604 470 L1583 440 Q1494 427 1402 539 L1385 570 L1358 555 L1310 552Z",
    1300, 332, 340, 240);
  const jewel = layer(ctx, art, "M1217 302 L1220 302 L1222 319 L1226 319 L1231 361 L1219 361 L1214 320 L1218 319Z", 1212, 300, 22, 64);
  const farJewel = layer(ctx, art, "M1073 390 L1083 386 L1086 421 L1075 424Z", 1071, 384, 18, 42);
  const fringe = layer(ctx, art, "M1102 129 Q1137 164 1126 243 Q1130 167 1094 146Z", 1092, 127, 48, 118);
  const lids = new Path2D(
    "M1038 253 Q1067 228 1093 239 L1089 249 Q1064 264 1045 266Z " +
    "M1130 223 Q1150 206 1184 214 L1181 227 Q1162 237 1129 237Z");
  const lidW = Math.max(156, eyelids.naturalWidth);
  const lidH = Math.max(64, eyelids.naturalHeight);
  const closedEyes = bakeSprite(lidW, lidH, (g) => {
    g.translate(-1034, -206);
    g.clip(lids);
    g.drawImage(eyelids, 1034, 206);
  });
  const openEyes = bakeSprite(lidW, lidH, (g) => {
    g.drawImage(art, 1034, 206, lidW, lidH, 0, 0, lidW, lidH);
  });
  // The iris stays fixed. Reveal the closed drawing from the upper lash down.
  function blink(amount: number) {
    if (amount <= 0) return;
    ctx.drawImage(closedEyes, 1034, 206);
    if (amount < .94) {
      ctx.save();
      ctx.clip(lids);
      const edge = new Path2D(), lash = new Path2D();
      const left = 242 + 3 * amount, right = 218 + 4 * amount;
      edge.moveTo(1041, 257 + 3 * amount);
      edge.quadraticCurveTo(1063, 240 + 18 * amount, 1091, left);
      lash.addPath(edge);
      lash.quadraticCurveTo(1063, 234 + 18 * amount, 1041, 257 + 3 * amount);
      edge.lineTo(1092, 268);
      edge.lineTo(1040, 268);
      edge.closePath();
      const other = new Path2D();
      other.moveTo(1131, 229 + 5 * amount);
      other.quadraticCurveTo(1150, 215 + 18 * amount, 1181, right);
      lash.addPath(other);
      lash.quadraticCurveTo(1150, 209 + 18 * amount, 1131, 229 + 5 * amount);
      edge.addPath(other);
      edge.lineTo(1183, 240);
      edge.lineTo(1129, 240);
      edge.closePath();
      ctx.save();
      ctx.clip(edge);
      ctx.drawImage(openEyes, 1034, 206);
      ctx.restore();
      ctx.fillStyle = "#301407";
      ctx.fill(lash);
      ctx.restore();
    }
  }
  // Occlusion fills under the two hanging bars, independent of the moving metal.
  const holes = new Path2D("M1216 318 L1227 318 L1232 362 L1218 362 L1213 320Z M1072 390 L1084 386 L1087 422 L1074 425Z");
  return (t: number) => {
    const inhale = .5 - .5 * cos(1.31 * t + .23 * sin(1.31 * t));
    cuirass(1175, 630, .0018 * inhale, 3.7 * inhale);
    shoulder(1370, 536, -.007 * inhale, 1.7 * inhale);
    ctx.fillStyle = "#412016";
    ctx.fill(holes);
    const swing = .052 * sin(3.65 * t) + .025 * sin(2.4 * t + .6) + .012 * sin(7.1 * t);
    jewel(1219, 304, swing);
    farJewel(1078, 388, swing * .67);
    fringe(1105, 140, .012 * sin(2 * t) + .006 * sin(3.8 * t));
    const cycle = t % 15;
    const dt = cycle - (cycle < 5 ? 2.25 : cycle < 10 ? 7.85 : 13.12);
    blink(Math.min(1, dt / .095, (.285 - dt) / .135));
  };
}

function swordsman(ctx: Context, art: HTMLImageElement, gate: HTMLImageElement) {
  // The gate is exposed only behind the ponytail. Keep the ear, tie and shoulder fixed.
  const behind = new Path2D(
    "M1314 141 Q1325 106 1381 120 L1416 191 L1512 253 L1514 293 L1590 344 L1672 342 L1672 680 L1575 675 L1546 582 L1501 479 L1470 468 L1455 394 Q1426 333 1403 321 Q1387 313 1350 305 L1331 246 L1329 172 Q1339 150 1314 141Z");
  const gateSprite = bakeSprite(
    Math.max(358, gate.naturalWidth),
    Math.max(574, gate.naturalHeight),
    (g) => {
      g.translate(-1314, -110);
      g.clip(behind);
      g.drawImage(gate, 1314, 110);
    },
  );
  const tail = layer(ctx, art,
    "M1310 142 Q1337 93 1376 164 C1396 206 1386 261 1486 323 Q1551 359 1572 362 Q1632 366 1672 418 " +
    "L1672 464 Q1639 398 1496 365 Q1554 418 1608 448 Q1657 476 1672 519 L1672 530 Q1660 496 1614 464 " +
    "Q1658 504 1672 569 L1672 605 Q1658 547 1574 471 C1600 511 1609 582 1558 592 Q1613 573 1557 483 " +
    "C1526 430 1478 433 1443 380 Q1469 425 1460 496 L1419 382 Q1400 327 1374 311 Q1344 256 1328 171 Q1339 151 1310 142Z",
    1308, 90, 364, 518);
  const silk = layer(ctx, art,
    "M1300 391 L1344 307 Q1382 308 1403 321 C1423 337 1431 383 1455 439 Q1513 572 1538 641 Q1544 651 1523 687 L1481 735 L1461 670 L1398 678 Q1352 705 1329 728 Q1320 678 1300 391Z",
    1298, 305, 250, 432);
  // Free tips lag behind the heavier bundle. At subpixel widths draw the
  // isolated strand directly so it never pulls pixels from the wooden gate.
  const locks = layer(ctx, art,
    "M1364 151 Q1393 193 1437 222 Q1493 251 1499 270 Q1484 246 1431 222 Q1388 198 1364 151Z " +
    "M1526 352 C1581 370 1624 337 1672 371 L1672 377 Q1639 351 1571 366Z",
    1362, 149, 310, 230);
  const strand = new Path2D("M1393 224 C1438 303 1517 274 1574 345 C1515 276 1437 309 1393 224Z");
  const light = ctx.createLinearGradient(1393, 0, 1574, 0);
  light.addColorStop(0, "#26204b");
  light.addColorStop(.52, "#c99ee8");
  light.addColorStop(1, "#b7afdf");
  const wisps = new Path2D("M1441 369 C1485 465 1567 478 1591 541 Q1584 514 1521 469 Q1479 438 1441 369Z " +
    "M1572 471 C1604 545 1599 592 1558 617 Q1622 585 1572 471Z M1636 512 Q1671 589 1634 615 Q1676 596 1636 512Z");
  return (t: number) => {
    const gust = .52 + .34 * sin(1.72 * t - .8) + .14 * sin(3.83 * t);
    const drift = .5 + .5 * sin(1.72 * t - 1.38);
    ctx.drawImage(gateSprite, 1314, 110);
    const angle = -.031 * gust - .015 * drift;
    ctx.save();
    ctx.translate(1331, 159);
    ctx.rotate(angle);
    ctx.translate(-1331, -159);
    ctx.fillStyle = light;
    ctx.fill(strand);
    ctx.fillStyle = "#201c39";
    ctx.fill(wisps);
    ctx.restore();
    locks(1331, 159, angle);
    tail(1331, 159, -.028 * gust);
    silk(1346, 306, -.012 * drift - .002 * sin(3.9 * t), 1.3 * (1 - cos(1.48 * t)));
  };
}

// A separate canvas shares object-fit and object-position with the picture. Its
// backing store stays CPU-rasterized (willReadFrequently) with pre-baked sprites
// so Windows WebView2 / Intel D3D11 never promotes a second 1672×941 GPU swapchain
// or stalls on per-frame full-image stencil clips (which triggered ~1s whole-window white flashes).
export function portrait(art: HTMLImageElement, scene: Scene, signal: AbortSignal) {
  const patch = new Image();
  patch.src = scene === "gilgamesh"
    ? new URL("../../assets/fate/eyelids.webp", import.meta.url).href
    : new URL("../../assets/fate/gate.webp", import.meta.url).href;
  let draw: ((wind: number, clock: number) => void) | undefined;
  const foliage = scene === "assassin" ? createLeaves(art) : undefined;
  Promise.all([art.decode(), patch.decode(), foliage]).then(([, , leaves]) => {
    if (signal.aborted) return;
    const canvas = document.createElement("canvas");
    canvas.className = "fate-portrait";
    canvas.setAttribute("aria-hidden", "true");
    canvas.width = art.naturalWidth;
    canvas.height = art.naturalHeight;
    const ctx = canvas.getContext("2d", { willReadFrequently: true });
    if (!ctx) return;
    const paint = scene === "gilgamesh" ? king(ctx, art, patch) : swordsman(ctx, art, patch);
    canvas.addEventListener("contextlost", () => canvas.remove(), { signal });
    draw = (t, clock) => {
      if (ctx.isContextLost?.()) return;
      if (scene === "assassin") ctx.clearRect(0, 0, canvas.width, canvas.height);
      else ctx.clearRect(944, 90, 728, 660);
      paint(t);
      leaves?.(ctx, clock, t);
      if (!canvas.isConnected) art.after(canvas);
    };
    signal.addEventListener("abort", () => {
      draw = undefined;
      canvas.remove();
      canvas.width = canvas.height = 0;
    }, { once: true });
  }).catch(error => {
    if (!signal.aborted) console.warn("Fate portrait unavailable", error);
  });
  return (t: number, clock: number) => draw?.(t, clock);
}
