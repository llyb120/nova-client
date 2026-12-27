// Nova Browser Page Runtime (CDP Isolated World "nova", zero page globals).
// Provides:
//   - Sleek Obsidian Cyber-Blade virtual mouse cursor (appears as soon as a session begins
//     operating, stays continuously visible across clicks/waits/screenshots/navigations with zero blink,
//     and dissolves & removes itself completely from DOM only when the session turn ends/detaches)
//   - Human minimum-jerk cubic Bezier kinematics (zero trail lines, dynamic optical tilt)
//   - Occlusion- & clip-aware single-pass viewport DOM indexer with clickable SVG/icon detection,
//     sr-only label-wrapped checkables, <select> options, and nested-control avoidance
//   - Framework-agnostic floating overlay/popover/tooltip detector (ignoring persistent corner widgets/docks)
//     + safe blank outsidePoint finder (works in top frame AND nested iframes)
//   - SPA primary scroll-container & coordinate-aware scroller detector + virtual grid & list collector
//   - Rich-editor protection (ProseMirror/Slate/Lexical/Monaco/CodeMirror), HTML5 DataTransfer drag,
//     read-only authGate/PDF/loadingHint detection, and inline wait_until/expect checks
(() => {
  const RUNTIME_HASH = '__NOVA_RUNTIME_HASH__';
  if (globalThis.__novaBrowser?.h === RUNTIME_HASH) return;
  try { globalThis.__novaBrowser?.cursor?.dismiss?.(true); } catch {}

  const IGNORE = '[data-nova-ignore]';
  const isTop = window.top === window;
  const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
  const compact = (s, max = 120) => String(s ?? '').replace(/\s+/g, ' ').trim().slice(0, max);
  const upperTag = (el) => String(el?.tagName || '').toUpperCase();
  const elementClassStr = (el) => {
    if (!el) return '';
    if (typeof el.className === 'string') return el.className;
    if (typeof el.className?.baseVal === 'string') return el.className.baseVal;
    return el.getAttribute?.('class') || '';
  };

  // -------------------- Persistent-During-Task Virtual Mouse Cursor (Top Frame Only) --------------------
  // Never vanishes during model thinking or waits; only unmounts cleanly when the task ends
  // (dismiss() called via turn-end / abort / detach) or after a 3-minute crash-orphan safety net.
  const ORPHAN_TTL_MS = 180000;
  let host = null, shadow = null, layerEl = null, ptrEl = null, ptrBodyEl = null, rippleEl = null, badgeEl = null;
  let cx = Math.round((window.innerWidth || 1280) * 0.5);
  let cy = Math.round((window.innerHeight || 800) * 0.5);
  let hasPos = false;
  let badgeVisible = false;
  let rippleFlip = false;
  let activePtrAnim = null, activeTiltAnim = null, flightState = null;
  let orphanTimer = 0, unmountTimer = 0, badgeTimer = 0, pressTimer = 0;

  function stopActiveFlight() {
    if (activePtrAnim) { try { activePtrAnim.cancel(); } catch {} activePtrAnim = null; }
    if (activeTiltAnim) { try { activeTiltAnim.cancel(); } catch {} activeTiltAnim = null; }
    if (ptrEl) ptrEl.style.transition = 'opacity 140ms ease-out';
    flightState = null;
  }

  function readComputedTransformPos(el) {
    if (!el || typeof getComputedStyle !== 'function') return null;
    try {
      const tr = getComputedStyle(el)?.transform;
      if (!tr || tr === 'none') return null;
      const m3 = tr.match(/^matrix3d\(([^)]+)\)$/);
      if (m3) {
        const vals = m3[1].split(',').map(Number);
        if (vals.length === 16 && Number.isFinite(vals[12]) && Number.isFinite(vals[13])) {
          return [vals[12], vals[13]];
        }
      }
      const m2 = tr.match(/^matrix\(([^)]+)\)$/);
      if (m2) {
        const vals = m2[1].split(',').map(Number);
        if (vals.length === 6 && Number.isFinite(vals[4]) && Number.isFinite(vals[5])) {
          return [vals[4], vals[5]];
        }
      }
    } catch {}
    return null;
  }

  function currentVisualPos() {
    if (flightState) {
      const now = performance.now();
      if (now < flightState.endAt) {
        const live = readComputedTransformPos(ptrEl);
        if (live && !(now - flightState.startAt < 16 && Math.hypot(live[0] - flightState.tx, live[1] - flightState.ty) < 0.5)) {
          return live;
        }
        return flightState.sampleAt(now);
      }
      flightState = null;
    }
    return [cx, cy];
  }

  function isFlyingTo(tx, ty, tol = 2.5) {
    return Boolean(
      flightState
      && performance.now() < flightState.endAt
      && Math.hypot(flightState.tx - tx, flightState.ty - ty) <= tol,
    );
  }

  function destroyHostNow() {
    stopActiveFlight();
    clearTimeout(orphanTimer); orphanTimer = 0;
    clearTimeout(unmountTimer); unmountTimer = 0;
    clearTimeout(badgeTimer); badgeTimer = 0;
    clearTimeout(pressTimer); pressTimer = 0;
    badgeVisible = false;
    if (host) {
      try { host.hidePopover?.(); } catch {}
      try { host.remove(); } catch {}
    }
    host = shadow = layerEl = ptrEl = ptrBodyEl = rippleEl = badgeEl = null;
  }

  function keepAlive() {
    if (!host?.isConnected) return;
    clearTimeout(orphanTimer);
    clearTimeout(unmountTimer); unmountTimer = 0;
    layerEl?.classList.remove('leaving');
    orphanTimer = setTimeout(() => dismissCursor(false), ORPHAN_TTL_MS);
  }

  function dismissCursor(immediate = false) {
    clearTimeout(orphanTimer); orphanTimer = 0;
    clearTimeout(unmountTimer); unmountTimer = 0;
    if (!host?.isConnected) { destroyHostNow(); return; }
    if (immediate || document.hidden) { destroyHostNow(); return; }
    layerEl?.classList.add('leaving');
    unmountTimer = setTimeout(destroyHostNow, 240);
  }

  function showCursor(x, y) {
    if (!isTop) return;
    if (Number.isFinite(x) && Number.isFinite(y)) {
      cx = clamp(x, 0, Math.max(1, innerWidth - 1));
      cy = clamp(y, 0, Math.max(1, innerHeight - 1));
      hasPos = true;
    } else if (!hasPos) {
      cx = Math.round((window.innerWidth || 1280) * 0.5);
      cy = Math.round((window.innerHeight || 800) * 0.45);
      hasPos = true;
    }
    if (isFlyingTo(cx, cy)) {
      keepAlive();
      return;
    }
    stopActiveFlight();
    placeCursor(cx, cy, 0);
  }

  function setShotHidden(_hidden) {
    // Keep cursor continuously visible during screenshots so live viewers never see it blink.
    keepAlive();
  }

  function ensureCursor() {
    if (!isTop) return false;
    clearTimeout(unmountTimer); unmountTimer = 0;
    if (host?.isConnected) {
      layerEl?.classList.remove('leaving');
      host.style.setProperty('visibility', 'visible', 'important');
      keepAlive();
      return true;
    }
    if (!document.documentElement) return false;
    try { document.getElementById('__nova-cursor-host')?.remove(); } catch {}

    host = document.createElement('div');
    host.id = '__nova-cursor-host';
    host.setAttribute('data-nova-ignore', '1');
    host.setAttribute('aria-hidden', 'true');
    host.setAttribute('popover', 'manual');
    host.style.cssText = [
      'all:initial', 'position:fixed', 'inset:0', 'width:100vw', 'height:100vh',
      'margin:0', 'padding:0', 'border:0', 'background:transparent', 'overflow:visible',
      'pointer-events:none', 'user-select:none', 'z-index:2147483647', 'contain:layout style',
    ].join('!important;') + '!important;';
    shadow = host.attachShadow({ mode: 'closed' });

    const style = document.createElement('style');
    style.textContent = `
      *{box-sizing:border-box;pointer-events:none!important;user-select:none!important}
      .layer{position:fixed;inset:0;width:100vw;height:100vh;overflow:visible;
             opacity:1;transition:opacity 220ms cubic-bezier(.4,0,.2,1)}
      .layer.leaving{opacity:0}
      .layer.leaving .ptr-body{transform:scale(.82)!important;transition:transform 220ms ease-in}
      .ripple{position:fixed;left:0;top:0;width:28px;height:28px;margin:-14px 0 0 -14px;border-radius:50%;
              border:1.5px solid rgba(56,189,248,.92);
              box-shadow:0 0 0 1px rgba(255,255,255,.55),0 0 10px rgba(56,189,248,.45);
              background:radial-gradient(circle,rgba(56,189,248,.22) 0%,rgba(56,189,248,0) 70%);
              will-change:transform,opacity;opacity:0;transform:translate3d(-999px,-999px,0) scale(.2)}
      @keyframes nova-tap-a{
        0%{opacity:.95;transform:var(--pos) scale(.22)}
        100%{opacity:0;transform:var(--pos) scale(1.42)}
      }
      @keyframes nova-tap-b{
        0%{opacity:.95;transform:var(--pos) scale(.22)}
        100%{opacity:0;transform:var(--pos) scale(1.42)}
      }
      .ripple.pop-a{animation:nova-tap-a 310ms cubic-bezier(.16,1,.3,1) forwards}
      .ripple.pop-b{animation:nova-tap-b 310ms cubic-bezier(.16,1,.3,1) forwards}
      .ptr{position:fixed;left:0;top:0;width:24px;height:26px;opacity:0;will-change:transform;
           transition:opacity 140ms ease-out}
      .ptr.on{opacity:1}
      .ptr-body{width:24px;height:26px;transform-origin:1.2px 1.0px;will-change:transform;
                filter:drop-shadow(0 3px 7px rgba(2,6,23,.44)) drop-shadow(0 0 5px rgba(56,189,248,.24))}
      .ptr.press .ptr-body{transform:scale(.84)!important;transition:transform 70ms cubic-bezier(.2,0,0,1)}
      .ptr svg{display:block;width:24px;height:26px;overflow:visible}
      .badge{position:fixed;left:0;top:0;margin:20px 0 0 15px;padding:2px 7px;border-radius:6px;
             background:rgba(9,11,18,.86);color:#e2e8f0;
             font:600 10.5px/1.4 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;
             letter-spacing:.02em;white-space:nowrap;
             border:1px solid rgba(148,163,184,.28);
             box-shadow:0 4px 12px rgba(2,6,23,.32);will-change:transform,opacity;
             opacity:0;transition:opacity 160ms ease}
      .badge.on{opacity:1}
    `;

    const layer = document.createElement('div');
    layer.className = 'layer';
    layer.innerHTML = `
      <div class="ripple"></div>
      <div class="ptr">
        <div class="ptr-body">
          <svg viewBox="0 0 26 28" aria-hidden="true">
            <defs>
              <linearGradient id="nb-l" x1="0%" y1="0%" x2="40%" y2="100%">
                <stop offset="0%" stop-color="#1e2538"/>
                <stop offset="100%" stop-color="#06080f"/>
              </linearGradient>
              <linearGradient id="nb-r" x1="0%" y1="0%" x2="100%" y2="85%">
                <stop offset="0%" stop-color="#3c4b68"/>
                <stop offset="48%" stop-color="#172033"/>
                <stop offset="100%" stop-color="#0b101d"/>
              </linearGradient>
              <linearGradient id="nb-sheen" x1="0%" y1="0%" x2="85%" y2="75%">
                <stop offset="0%" stop-color="#38bdf8" stop-opacity="0.42"/>
                <stop offset="55%" stop-color="#818cf8" stop-opacity="0.14"/>
                <stop offset="100%" stop-color="#6366f1" stop-opacity="0"/>
              </linearGradient>
              <linearGradient id="nb-spine" x1="0%" y1="0%" x2="60%" y2="100%">
                <stop offset="0%" stop-color="#ffffff" stop-opacity="0.95"/>
                <stop offset="45%" stop-color="#38bdf8" stop-opacity="0.88"/>
                <stop offset="100%" stop-color="#6366f1" stop-opacity="0.22"/>
              </linearGradient>
            </defs>
            <g transform="translate(-1.2,-1.0)">
              <path d="M1.2 1.0 L3.1 21.8 L8.7 15.6 L18.2 14.1 Z"
                    fill="#ffffff" stroke="#ffffff" stroke-width="2.1" stroke-linejoin="round"/>
              <path d="M1.2 1.0 L3.1 21.8 L8.7 15.6 Z" fill="url(#nb-l)"/>
              <path d="M1.2 1.0 L8.7 15.6 L18.2 14.1 Z" fill="url(#nb-r)"/>
              <path d="M1.2 1.0 L8.7 15.6 L18.2 14.1 Z" fill="url(#nb-sheen)"/>
              <path d="M1.5 1.8 L8.6 15.2" stroke="url(#nb-spine)" stroke-width="1.05" stroke-linecap="round"/>
              <path d="M2.2 1.9 L17.0 13.4" stroke="#e0f2fe" stroke-width="0.6" stroke-linecap="round" opacity="0.45"/>
            </g>
          </svg>
        </div>
      </div>
      <div class="badge"></div>
    `;

    shadow.append(style, layer);
    document.documentElement.append(host);
    try { host.showPopover?.(); } catch {}
    layerEl = layer;
    rippleEl = shadow.querySelector('.ripple');
    ptrEl = shadow.querySelector('.ptr');
    ptrBodyEl = shadow.querySelector('.ptr-body');
    badgeEl = shadow.querySelector('.badge');
    keepAlive();
    return true;
  }

  const fmtTranslate3d = (x, y) => `translate3d(${x.toFixed(1)}px,${y.toFixed(1)}px,0)`;

  function placeCursor(x, y, tiltDeg = 0) {
    cx = x; cy = y; hasPos = true;
    if (!ensureCursor()) return;
    ptrEl.classList.add('on');
    ptrEl.style.transform = fmtTranslate3d(x, y);
    if (ptrBodyEl && !ptrEl.classList.contains('press')) {
      ptrBodyEl.style.transform = Math.abs(tiltDeg) > 0.08 ? `rotate(${tiltDeg.toFixed(2)}deg)` : '';
    }
    if (badgeVisible && badgeEl) {
      badgeEl.style.transform = fmtTranslate3d(x, y);
    }
  }

  function showBadge(text, ttl = 520) {
    if (!text) {
      badgeVisible = false;
      badgeEl?.classList.remove('on');
      return;
    }
    if (!ensureCursor()) return;
    clearTimeout(badgeTimer);
    badgeVisible = true;
    badgeEl.textContent = text;
    badgeEl.style.transform = fmtTranslate3d(cx, cy);
    badgeEl.classList.add('on');
    if (ttl > 0) {
      badgeTimer = setTimeout(() => {
        badgeVisible = false;
        badgeEl?.classList.remove('on');
      }, ttl);
    }
  }

  const nextFrame = () => new Promise(resolve => {
    let done = false;
    const finish = () => { if (!done) { done = true; clearTimeout(t); resolve(); } };
    const t = setTimeout(finish, 22);
    requestAnimationFrame(finish);
  });

  const pause = ms => new Promise(r => setTimeout(r, ms));

  // Exact solver for CSS/WAAPI cubic-bezier(0.22, 1, 0.36, 1) (strictly monotonic, x'(u) >= 0.627).
  function easeCursorBezier(p) {
    const x = clamp(p, 0, 1);
    if (x <= 0 || x >= 1) return x;
    let u = x;
    for (let i = 0; i < 5; i++) {
      const xu = ((0.58 * u - 0.24) * u + 0.66) * u;
      const dxu = (1.74 * u - 0.48) * u + 0.66;
      u = clamp(u - (xu - x) / dxu, 0, 1);
    }
    const inv = 1 - u;
    return 1 - inv * inv * inv;
  }

  function launchGpuKeyframes(keyframes, dur, tx, ty, sampleAt, peakTiltDeg = 0) {
    stopActiveFlight();
    cx = tx; cy = ty; hasPos = true;
    ptrEl.classList.add('on');
    const startAt = performance.now();
    flightState = { startAt, endAt: startAt + dur, tx, ty, sampleAt };
    if (typeof ptrEl.animate === 'function') {
      ptrEl.style.transform = fmtTranslate3d(tx, ty);
      activePtrAnim = ptrEl.animate(keyframes, {
        duration: dur,
        easing: 'cubic-bezier(0.22, 1, 0.36, 1)',
      });
      activePtrAnim.onfinish = () => {
        if (flightState?.endAt === startAt + dur) flightState = null;
        activePtrAnim = null;
      };
      if (ptrBodyEl && Math.abs(peakTiltDeg) > 0.12 && !ptrEl.classList.contains('press') && typeof ptrBodyEl.animate === 'function') {
        activeTiltAnim = ptrBodyEl.animate(
          [
            { transform: 'rotate(0deg)', offset: 0 },
            { transform: `rotate(${peakTiltDeg.toFixed(2)}deg)`, offset: 0.35 },
            { transform: 'rotate(0deg)', offset: 1 },
          ],
          { duration: dur, easing: 'cubic-bezier(0.22, 1, 0.36, 1)' },
        );
        activeTiltAnim.onfinish = () => { activeTiltAnim = null; };
      }
    } else {
      const first = keyframes[0]?.transform || fmtTranslate3d(tx, ty);
      ptrEl.style.transition = 'none';
      ptrEl.style.transform = first;
      ptrEl.style.transition = `transform ${dur}ms cubic-bezier(0.22,1,0.36,1),opacity 140ms ease-out`;
      ptrEl.style.transform = fmtTranslate3d(tx, ty);
    }
  }

  // Non-blocking 60fps+ GPU-composited cubic-bezier cursor glide (never stalls CDP input dispatch!).
  async function moveTo(tx, ty, durationHintMs) {
    tx = clamp(Number(tx) || 0, 0, Math.max(1, innerWidth - 1));
    ty = clamp(Number(ty) || 0, 0, Math.max(1, innerHeight - 1));
    if (!ensureCursor()) { cx = tx; cy = ty; hasPos = true; return [tx, ty]; }
    showBadge('', 0);

    const [sx, sy] = hasPos
      ? currentVisualPos()
      : [
          clamp(tx + (Math.random() < 0.5 ? -1 : 1) * (8 + Math.random() * 10), 8, Math.max(8, innerWidth - 8)),
          clamp(ty + (10 + Math.random() * 10), 8, Math.max(8, innerHeight - 8)),
        ];
    const dx = tx - sx, dy = ty - sy;
    const dist = Math.hypot(dx, dy);

    if (document.hidden || dist < 3 || durationHintMs === 0) {
      stopActiveFlight();
      placeCursor(tx, ty, 0);
      return [tx, ty];
    }

    const fitts = 52 + 36 * Math.log2(1 + dist / 28) + (Math.random() * 10 - 5);
    const crispStep = durationHintMs > 0 && durationHintMs <= 60;
    const fastBatch = durationHintMs > 60 && durationHintMs <= 100;
    const dur = crispStep
      ? clamp(Math.round(durationHintMs), 18, 55)
      : (fastBatch
        ? clamp(Math.round(fitts * 0.62), 36, 95)
        : clamp(Math.round(fitts * 0.85), 48, 140));

    const ux = dx / dist, uy = dy / dist;
    const nx = -uy, ny = ux;
    const side = Math.random() < 0.5 ? 1 : -1;
    // Gentle single-sided arc capped at <=16px (never flips sign into an S-curve wobble).
    const arc1 = side * clamp(dist * (0.02 + Math.random() * 0.025), 0, 16);
    const arc2 = arc1 * 0.45;
    const p1x = clamp(sx + dx * 0.30 + nx * arc1, 4, Math.max(4, innerWidth - 4));
    const p1y = clamp(sy + dy * 0.30 + ny * arc1, 4, Math.max(4, innerHeight - 4));
    const p2x = clamp(sx + dx * 0.68 + nx * arc2, 4, Math.max(4, innerWidth - 4));
    const p2y = clamp(sy + dy * 0.68 + ny * arc2, 4, Math.max(4, innerHeight - 4));

    const evalBezier = t => {
      const inv = 1 - t;
      return [
        inv * inv * inv * sx + 3 * inv * inv * t * p1x + 3 * inv * t * t * p2x + t * t * t * tx,
        inv * inv * inv * sy + 3 * inv * inv * t * p1y + 3 * inv * t * t * p2y + t * t * t * ty,
      ];
    };
    const stops = [0, 0.25, 0.52, 0.78, 1];
    const keyframes = stops.map(s => {
      const [bx, by] = evalBezier(s);
      return { transform: fmtTranslate3d(bx, by), offset: s };
    });
    const startAt = performance.now();
    const sampleAt = now => evalBezier(easeCursorBezier((now - startAt) / dur));
    const peakTilt = clamp((dx / dur) * 2.2, -5.2, 5.2);
    launchGpuKeyframes(keyframes, dur, tx, ty, sampleAt, peakTilt);
    return [tx, ty];
  }

  function clickFx(x, y) {
    cx = x; cy = y; hasPos = true;
    if (!ensureCursor()) return;
    if (!isFlyingTo(x, y)) {
      stopActiveFlight();
      placeCursor(x, y, 0);
    }
    clearTimeout(pressTimer);
    ptrEl.classList.add('press');
    pressTimer = setTimeout(() => {
      ptrEl?.classList.remove('press');
      if (ptrBodyEl) ptrBodyEl.style.transform = '';
    }, 105);
    rippleEl.style.setProperty('--pos', fmtTranslate3d(x, y));
    rippleFlip = !rippleFlip;
    rippleEl.classList.remove(rippleFlip ? 'pop-b' : 'pop-a');
    rippleEl.classList.add(rippleFlip ? 'pop-a' : 'pop-b');
  }

  let dragAnimGen = 0;
  function dragFx(phase, x, y) {
    dragAnimGen++;
    cx = x; cy = y; hasPos = true;
    if (!ensureCursor()) return;
    if (phase === 'start') {
      stopActiveFlight();
      placeCursor(x, y, 0);
      ptrEl.classList.add('press');
    } else if (phase === 'end') {
      ptrEl.classList.remove('press');
      if (ptrBodyEl) ptrBodyEl.style.transform = '';
      if (!isFlyingTo(x, y, 4)) {
        stopActiveFlight();
        placeCursor(x, y, 0);
      }
    } else {
      stopActiveFlight();
      placeCursor(x, y, 0);
    }
  }

  // Smooth continuous drag trajectory: current visual cursor -> source (x1, y1) -> curved arc -> target (x2, y2) (zero teleport snaps!).
  function glideDrag(x1, y1, x2, y2, durMs = 240) {
    dragAnimGen++;
    if (!ensureCursor()) { cx = x2; cy = y2; hasPos = true; return; }
    const [vx, vy] = hasPos ? currentVisualPos() : [x1, y1];
    if (document.hidden || durMs <= 0) {
      stopActiveFlight();
      placeCursor(x2, y2, 0);
      return;
    }
    const mainDur = clamp(Number(durMs) || 240, 60, 1500);
    const leadDist = Math.hypot(x1 - vx, y1 - vy);
    const hasLead = hasPos && leadDist > 2.5;
    const leadDur = hasLead ? clamp(Math.round(leadDist * 0.22), 28, 72) : 0;
    const totalDur = mainDur + leadDur;
    const leadOff = hasLead ? clamp(leadDur / totalDur, 0.08, 0.35) : 0;

    const dx = x2 - x1, dy = y2 - y1;
    const dist = Math.hypot(dx, dy);
    const nx = dist > 1 ? -dy / dist : 0;
    const ny = dist > 1 ? dx / dist : 0;
    const arcAmp = Math.min(8, dist * 0.025);

    const evalArc = s => {
      const arc = Math.sin(Math.PI * s) * arcAmp;
      return [x1 + dx * s + nx * arc, y1 + dy * s + ny * arc];
    };

    const keyframes = [];
    if (hasLead) {
      keyframes.push({ transform: fmtTranslate3d(vx, vy), offset: 0 });
      keyframes.push({ transform: fmtTranslate3d(x1, y1), offset: Number(leadOff.toFixed(3)) });
      for (const s of [0.25, 0.5, 0.75]) {
        const [ax, ay] = evalArc(s);
        const off = leadOff + (1 - leadOff) * s;
        keyframes.push({ transform: fmtTranslate3d(ax, ay), offset: Number(off.toFixed(3)) });
      }
      keyframes.push({ transform: fmtTranslate3d(x2, y2), offset: 1 });
    } else {
      keyframes.push({ transform: fmtTranslate3d(vx, vy), offset: 0 });
      for (const s of [0.25, 0.5, 0.75]) {
        const [ax, ay] = evalArc(s);
        keyframes.push({ transform: fmtTranslate3d(ax, ay), offset: s });
      }
      keyframes.push({ transform: fmtTranslate3d(x2, y2), offset: 1 });
    }

    const startAt = performance.now();
    const sampleAt = now => {
      const p = easeCursorBezier((now - startAt) / totalDur);
      if (hasLead && p < leadOff) {
        const lp = p / leadOff;
        return [vx + (x1 - vx) * lp, vy + (y1 - vy) * lp];
      }
      const sp = hasLead ? (p - leadOff) / Math.max(0.01, 1 - leadOff) : p;
      return evalArc(clamp(sp, 0, 1));
    };
    ptrEl.classList.add('press');
    launchGpuKeyframes(keyframes, totalDur, x2, y2, sampleAt, 0);
  }

  // -------------------- DOM Helpers, Persistent Monotonic SoM IDs & Occlusion-Aware Indexer --------------------
  const nodes = new Map();
  const elementMetaById = new Map();
  const MAX_ELEMENT_META = 2000;
  let elToId = new WeakMap();
  let monotonicId = 0;

  const normAccName = s => String(s ?? '').replace(/\s+/g, ' ').trim().toLowerCase();

  function recordElementMeta(id, meta) {
    const numId = Number(id);
    if (!Number.isFinite(numId) || numId <= 0) return;
    if (elementMetaById.has(numId)) elementMetaById.delete(numId);
    elementMetaById.set(numId, meta);
    while (elementMetaById.size > MAX_ELEMENT_META) {
      const oldest = elementMetaById.keys().next().value;
      elementMetaById.delete(oldest);
    }
  }

  function isInDataRow(el) {
    if (!el || !el.closest) return false;
    if (el.closest('[role=listitem],[role=option],[role=gridcell],td,li')) return true;
    return Boolean(el.closest('tr,[role=row]') && !el.closest('thead,th,[role=columnheader]'));
  }

  // A selected filter is not proof that the table underneath has been refreshed.
  // Only interpret explicit, adjacent result labels. Never infer readiness from
  // a page-wide spinner or a word found in an unrelated table cell.
  const resultContainers = 'table,[role=table],[role=grid],[role=treegrid],[role=listbox],[role=list]';
  let observedResults = [];
  function resultState(table) {
    if (table.closest('[aria-busy="true"],.ant-spin-spinning')) return { loading: true };
    const status = table.previousElementSibling;
    if (!status || status.childElementCount > 4 || !isChildElVisible(document, status)) return null;
    const label = compact(status.innerText, 100);
    if (/^(?:正在加载|正在查询|正在刷新|加载中|查询中|刷新中|loading\b|refreshing\b)/i.test(label)) {
      return { loading: true };
    }
    const filter = status.previousElementSibling;
    if (!filter || filter.childElementCount > 4 || !isChildElVisible(document, filter)) return null;
    const selected = compact(filter.innerText, 80).match(/^(?:筛选(?:条件)?|所选期间|filter)\s*[:：]\s*(.{1,40})$/i)?.[1];
    if (!selected) return null;
    const loaded = label.match(/^(?:结果范围|当前结果|已应用|applied filter)\s*[:：]\s*(.{1,40})$/i)?.[1]
      || label.match(/^(.{1,40}?)(?:报表|数据|结果)已(?:更新|加载)$/)?.[1];
    if (!loaded) return null;
    return { selected, loaded, needsApply: normAccName(selected) !== normAccName(loaded) };
  }

  function rowEvidence(el, regions) {
    const row = el.closest?.('tr,[role=row],[role=option],[role=listitem],li');
    if (!row || el.closest('thead,th,[role=columnheader]')) return null;
    const table = row.closest(resultContainers);
    let state;
    if (table) {
      if (regions && !regions.has(table)) regions.set(table, resultState(table));
      state = regions ? regions.get(table) : resultState(table);
    }
    // Virtualizers reuse connected nodes. Preserve digits and business keys,
    // even if the action label, DOM object and screen location are unchanged.
    if (!table && upperTag(row) === 'LI' && !row.closest('[role=list]')) return null;
    const key = row.getAttribute('data-row-id') || row.getAttribute('data-key')
      || row.getAttribute('data-id') || row.getAttribute('row-id') || '';
    const label = compact(row.innerText, 160);
    return {
      key, label,
      identity: JSON.stringify([key, label, state?.loaded || '', elementAttrKey(el)]),
      loading: !state?.needsApply && (state?.loading || row.getAttribute('aria-busy') === 'true'),
      blocked: state?.needsApply ? '筛选与结果不一致，请先应用筛选或查询'
        : state?.loading || row.getAttribute('aria-busy') === 'true' ? '结果正在刷新，请等待新结果' : '',
    };
  }

  function checkRow(el, entry) {
    if (!entry?.inDataRow && !entry?.rowIdentity) return;
    const current = rowEvidence(el);
    if (current?.blocked) throw Error('TARGET_BLOCKED: ' + current.blocked);
    if (entry.rowIdentity && current?.identity !== entry.rowIdentity) {
      throw Error('TARGET_BLOCKED: 目标行已变化，请按最新结果中的行标识和控件编号重新定位');
    }
  }

  // Passive capture-phase copy/cut capture (up to 16KB TSV/text, zero OS clipboard contention).
  const MAX_CLIPBOARD_CHARS = 16384;
  let lastCopied = { text: '', ts: 0 };
  const recordCopied = (e) => {
    try {
      let txt = '';
      try { txt = e?.clipboardData?.getData?.('text/plain') || ''; } catch {}
      if (!txt) {
        const ae = activeDeep();
        if (ae && (ae.tagName === 'INPUT' || ae.tagName === 'TEXTAREA') && typeof ae.value === 'string') {
          const s = ae.selectionStart ?? 0, end = ae.selectionEnd ?? 0;
          if (end > s) txt = ae.value.slice(s, end);
        }
      }
      if (!txt) {
        txt = window.getSelection?.()?.toString?.() || '';
      }
      if (txt) {
        lastCopied = { text: String(txt).slice(0, MAX_CLIPBOARD_CHARS), ts: Date.now() };
      }
    } catch {}
  };
  try {
    document.addEventListener('copy', recordCopied, { capture: true, passive: true });
    document.addEventListener('cut', recordCopied, { capture: true, passive: true });
  } catch {}

  function drainCopiedText(sinceTs = 0) {
    if (!lastCopied.text || lastCopied.ts < sinceTs) return null;
    const out = lastCopied.text;
    lastCopied = { text: '', ts: 0 };
    return out;
  }

  function elementAttrKey(el) {
    if (!el || el.nodeType !== 1) return '';
    const raw = el.getAttribute('data-testid')
      || el.getAttribute('data-row-id')
      || el.getAttribute('data-id')
      || el.getAttribute('id')
      || el.getAttribute('name')
      || el.getAttribute('aria-controls')
      || (el.tagName === 'A' ? el.getAttribute('href') : '')
      || '';
    return compact(raw, 80);
  }

  function assignElementId(el, idOffset = 0) {
    let id = elToId.get(el);
    if (idOffset > 0) {
      if (!id || id <= idOffset) {
        id = Math.max(idOffset, monotonicId) + 1;
        monotonicId = id;
        elToId.set(el, id);
      } else if (id > monotonicId) {
        monotonicId = id;
      }
      return id;
    }
    if (!id) {
      id = ++monotonicId;
      elToId.set(el, id);
    }
    return id;
  }

  function pruneDisconnectedNodes() {
    if (nodes.size <= 2000) return;
    const keepMinId = Math.max(0, monotonicId - 500);
    for (const [k, v] of nodes) {
      if (k < keepMinId) {
        const el = v?.ref?.deref();
        if (!el || !el.isConnected) nodes.delete(k);
      }
    }
  }

  const isIgnored = el => !el || el.nodeType !== 1 || Boolean(el.closest?.(IGNORE));
  const parentOf = el => el?.assignedSlot || el?.parentElement || el?.getRootNode?.()?.host || null;
  const containsDeep = (root, child) => {
    for (let n = child; n; n = parentOf(n)) if (n === root) return true;
    return false;
  };

  function activeDeep() {
    let el = document.activeElement;
    while (el?.shadowRoot?.activeElement) el = el.shadowRoot.activeElement;
    return el && !isIgnored(el) ? el : null;
  }

  function hitDeep(x, y) {
    let el = document.elementFromPoint(x, y);
    while (el?.shadowRoot) {
      const next = el.shadowRoot.elementFromPoint(x, y);
      if (!next || next === el) break;
      el = next;
    }
    return el && !isIgnored(el) ? el : null;
  }

  const RICH_EDITOR_SELECTOR = '.ProseMirror,[data-slate-editor="true"],[data-lexical-editor="true"],.ql-editor,.cm-content,.monaco-editor,[data-testid="slate-editor"]';
  const NATIVE_EDITABLE_DESC_SELECTOR = [
    'input:not([type=hidden]):not([type=button]):not([type=submit]):not([type=reset]):not([type=checkbox]):not([type=radio]):not([type=file]):not([type=image]):not([type=range]):not([type=color])',
    'textarea',
    '[contenteditable]:not([contenteditable="false"])',
    RICH_EDITOR_SELECTOR,
  ].join(',');

  function isRichEditor(el) {
    if (!el || el.nodeType !== 1) return false;
    return Boolean(el.matches?.(RICH_EDITOR_SELECTOR) || el.closest?.(RICH_EDITOR_SELECTOR));
  }

  function isNativeEditable(el) {
    if (!el || el.nodeType !== 1) return false;
    if (el.disabled || el.readOnly) return false;
    if (el.isContentEditable) return true;
    if (isRichEditor(el)) return true;
    const tag = el.tagName;
    if (tag === 'TEXTAREA') return true;
    if (tag === 'INPUT') {
      const t = (el.type || 'text').toLowerCase();
      return !['button', 'submit', 'reset', 'checkbox', 'radio', 'file', 'image', 'hidden', 'range', 'color'].includes(t);
    }
    return false;
  }

  function isEditable(el) {
    if (isNativeEditable(el)) return true;
    if (!el || el.nodeType !== 1 || el.disabled || el.readOnly) return false;
    const role = el.getAttribute('role');
    return role === 'textbox' || role === 'searchbox' || role === 'combobox';
  }

  function resolveEditableNode(el) {
    if (!el || el.nodeType !== 1 || !el.isConnected) return null;
    if (isNativeEditable(el)) return el;
    const searchIn = (root) => {
      if (!root?.querySelectorAll) return null;
      for (const n of root.querySelectorAll(NATIVE_EDITABLE_DESC_SELECTOR)) {
        if (!isIgnored(n) && isNativeEditable(n)) return n;
      }
      return null;
    };
    const direct = searchIn(el) || searchIn(el.shadowRoot);
    if (direct) return direct;
    const active = activeDeep();
    if (active && containsDeep(el, active) && isNativeEditable(active)) return active;
    return null;
  }

  const PICKER_HINT_RE = /\b(date|time|calendar|picker|select|dropdown|cascader|month|year|range)\b|日期|时间|选择|下拉|月份|年份/i;

  function isNonStandardPicker(el) {
    if (!el || el.nodeType !== 1) return false;
    const hasPopup = (el.getAttribute('aria-haspopup') || '').toLowerCase();
    if (['listbox', 'dialog', 'menu', 'tree', 'grid'].includes(hasPopup)) return true;
    if (el.tagName === 'INPUT' && el.readOnly && !el.disabled) {
      const hint = `${el.getAttribute('placeholder') || ''} ${el.getAttribute('aria-label') || ''} ${typeof el.className === 'string' ? el.className : ''}`;
      if (PICKER_HINT_RE.test(hint) || el.closest?.('[class*="picker"],[class*="select"],[class*="date"]')) return true;
    }
    return false;
  }

  const ICON_GLYPH_RE = /^[↑↓↕⇅▲▼△▽▴▾▸◂←→↔×✕✖+−\-≡⋮⋯⚙↻↺‹›«»•·]+$/;
  const SORT_ARROW_TEXT_RE = /^[\s()（）[\]【】]*([↑↓↕⇅▲▼△▽▴▾▸◂]+)[\s()（）[\]【】]*$/;
  const SORT_CLASS_RE = /\b(sort|arrow|chevron|caret)\b|sort[-_]|arrow[-_]/i;
  const GENERIC_ICON_RE = /^(close|x|×|✕|✖|clear|remove|delete|del|cancel|icon|more|info|help|arrow|down|up|chevron|dropdown|toggle|edit|search|reset|sort|asc|desc|ascending|descending|↑|↓|↕|⇅|▲|▼|▴|▾|▸|◂|关闭|删除|移除|清除|清空|取消|更多|详情|帮助|展开|收起|排序|升序|降序|搜索|编辑|重置)?$/i;

  function inferIconGlyph(el, base = '') {
    if (base && ICON_GLYPH_RE.test(base)) return base;
    const sortMatch = base ? base.match(SORT_ARROW_TEXT_RE) : null;
    if (sortMatch) return sortMatch[1];
    const tag = upperTag(el);
    const svg = (tag === 'SVG' || tag === 'I') ? el : el.querySelector?.('svg,i');
    const cls = [
      elementClassStr(el),
      el.getAttribute?.('data-icon') || '',
      el.getAttribute?.('aria-label') || '',
      el.getAttribute?.('title') || '',
      svg ? elementClassStr(svg) : '',
      svg?.getAttribute?.('data-icon') || '',
    ].join(' ');
    if (/arrow[-_]?up|caret[-_]?up|chevron[-_]?up|sort[-_]?asc|ascending|升序/i.test(cls)) return '↑';
    if (/arrow[-_]?down|caret[-_]?down|chevron[-_]?down|sort[-_]?desc|descending|降序/i.test(cls)) return '↓';
    if (/sort|order|排序/i.test(cls)) return '⇅';
    return '';
  }

  function rawElementName(el) {
    const labelledBy = el.getAttribute('aria-labelledby');
    if (labelledBy?.trim()) {
      const root = el.getRootNode?.() || document;
      const t = labelledBy.trim().split(/\s+/)
        .map(id => (root.getElementById?.(id) || document.getElementById(id))?.textContent || '')
        .join(' ');
      if (t.trim()) return compact(t, 100);
    }
    const aria = el.getAttribute('aria-label');
    if (aria?.trim()) return compact(aria, 100);
    if (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT') {
      const ph = el.getAttribute('placeholder');
      const labels = el.labels;
      if (labels?.length) {
        const lt = Array.from(labels, l => l.textContent || '').join(' ');
        if (lt.trim()) return compact(lt, 100);
      }
      if (el.tagName === 'INPUT' && (el.type === 'submit' || el.type === 'button') && el.value) {
        return compact(el.value, 100);
      }
      if (el.tagName === 'INPUT' && el.type === 'image' && el.alt) {
        return compact(el.alt, 100);
      }
      if (ph?.trim()) return compact(ph, 100);
      const describedBy = el.getAttribute('aria-describedby');
      if (describedBy?.trim()) {
        const root = el.getRootNode?.() || document;
        const dt = describedBy.trim().split(/\s+/)
          .map(id => (root.getElementById?.(id) || document.getElementById(id))?.textContent || '')
          .join(' ');
        if (dt.trim()) return compact(dt, 80);
      }
      if (el.name) return compact(el.name, 80);
      // Infer anonymous field context from preceding sibling label or owning table column header
      const prev = el.previousElementSibling;
      if (prev && !prev.matches?.('input,select,textarea,button')) {
        const pt = compact(prev.textContent || '', 48);
        if (pt) return pt;
      }
      const td = el.closest?.('td');
      if (td && td.cellIndex >= 0) {
        const table = td.closest('table');
        const th = table?.querySelectorAll('thead th, tr:first-child th')?.[td.cellIndex];
        const ht = compact(th?.textContent || '', 48);
        if (ht) return ht;
      }
    }
    const txt = el.innerText || el.textContent || '';
    if (txt.trim()) return compact(txt, 100);
    const alt = el.getAttribute('title') || el.getAttribute('alt')
      || el.querySelector?.('img[alt]')?.getAttribute('alt')
      || (upperTag(el) === 'SVG' ? el.querySelector?.('title')?.textContent : el.querySelector?.('svg title')?.textContent) || '';
    if (alt.trim()) return compact(alt, 100);
    const hint = el.getAttribute('data-testid') || el.getAttribute('data-icon') || el.getAttribute('name') || '';
    return compact(hint, 60);
  }

  function elementName(el, rect) {
    const base = rawElementName(el);
    const r = (rect && Number.isFinite(rect.left) && Number.isFinite(rect.top) && Number.isFinite(rect.bottom))
      ? rect
      : el.getBoundingClientRect();
    const isSmall = r.width <= 80 && r.height <= 80;
    const isSortGlyph = Boolean(base && SORT_ARROW_TEXT_RE.test(base));
    if (isSmall && (GENERIC_ICON_RE.test(base) || ICON_GLYPH_RE.test(base) || isSortGlyph)) {
      const glyph = inferIconGlyph(el, base);
      let p = el.parentElement;
      for (let depth = 0; depth < 2 && p && p !== document.body; depth++, p = p.parentElement) {
        const pr = p.getBoundingClientRect();
        if (pr.width <= 420 && pr.height <= 64) {
          const inp = p.querySelector('input:not([type=hidden]):not([type=checkbox]):not([type=radio]),textarea');
          if (inp && inp !== el) {
            const inpHint = compact(inp.getAttribute('placeholder') || inp.getAttribute('aria-label') || inp.value || 'input', 36);
            return `${base || 'clear'} (in input: ${inpHint})`;
          }
        }
        if (pr.width <= 520 && pr.height <= 72) {
          const rawPt = compact(p.innerText || p.textContent || '', 64);
          const cleanPt = (base && (ICON_GLYPH_RE.test(base) || isSortGlyph))
            ? compact(rawPt.split(base).join(' ').replace(/\(\s*\)|（\s*）/g, ' '), 56)
            : compact(rawPt, 56);
          if (cleanPt && cleanPt.toLowerCase() !== base.toLowerCase() && cleanPt.length <= 56) {
            if (glyph) return `${cleanPt} ${glyph}`;
            return `${base || 'icon'} (in: ${cleanPt})`;
          }
        } else {
          break;
        }
      }
      // Wide toolbar fallback: derive concise label from horizontally adjacent preceding sibling text (e.g. "Sorted by Revenue($) ↑").
      let sib = el.previousElementSibling;
      for (let hops = 0; hops < 2 && sib; hops++, sib = sib.previousElementSibling) {
        if (isIgnored(sib)) continue;
        const sr = sib.getBoundingClientRect?.();
        if (!sr || sr.width <= 0 || sr.height <= 0) continue;
        const sameRow = Math.abs((sr.top + sr.bottom) * 0.5 - (r.top + r.bottom) * 0.5) <= 28;
        const gap = r.left - sr.right;
        if (!sameRow || gap < -12 || gap > 220) continue;
        const stxt = compact(sib.innerText || sib.textContent || '', 56);
        if (stxt && !ICON_GLYPH_RE.test(stxt) && stxt.toLowerCase() !== base.toLowerCase()) {
          return glyph ? `${stxt} ${glyph}` : `${base || 'icon'} (in: ${stxt})`;
        }
      }
      if (!base && glyph) return glyph;
    }
    return base;
  }

  function focusedInfo() {
    const el = activeDeep();
    if (!el || el === document.body || el === document.documentElement) return null;
    const isPwd = el.tagName === 'INPUT' && el.type === 'password';
    const rawVal = el.isContentEditable ? el.innerText : ('value' in el ? el.value : undefined);
    return {
      tag: el.tagName.toLowerCase(),
      role: el.getAttribute('role') || undefined,
      name: elementName(el) || undefined,
      editable: isEditable(el),
      value: rawVal === undefined ? undefined : (isPwd ? '***' : compact(rawVal, 120)),
    };
  }

  const INTERACTIVE_ANCESTOR = [
    'a[href]', 'button', 'input:not([type=hidden])', 'textarea', 'select', 'summary',
    '[role=button]', '[role=link]', '[role=tab]', '[role=checkbox]', '[role=radio]',
    '[role=switch]', '[role=combobox]', '[role=menuitem]', '[role=menuitemcheckbox]',
    '[role=menuitemradio]', '[role=option]', '[role=textbox]', '[role=searchbox]',
    '[contenteditable]:not([contenteditable=false])', '[onclick]',
  ].join(',');

  const NESTED_CONTROL = [
    'button', 'a[href]', 'input:not([type=hidden])', 'select', 'textarea',
    '[role=button]', '[role=link]', '[role=checkbox]', '[role=radio]', '[role=switch]',
  ].join(',');

  const SEMANTIC = [
    INTERACTIVE_ANCESTOR, RICH_EDITOR_SELECTOR, 'canvas', 'iframe', '[tabindex]:not([tabindex="-1"])',
  ].join(',');

  const OVERLAY_SELECTOR = [
    '[role=dialog]', '[role=alertdialog]', '[role=listbox]', '[role=menu]',
    '[role=tooltip]', '[data-radix-popper-content-wrapper]',
    '.ant-popover:not(.ant-popover-hidden)',
    '.ant-dropdown:not(.ant-dropdown-hidden)',
    '.ant-select-dropdown:not(.ant-select-dropdown-hidden)',
    '.ant-picker-dropdown:not(.ant-picker-dropdown-hidden)',
    '.ant-cascader-dropdown:not(.ant-cascader-dropdown-hidden)',
    '.ant-modal-content', '.ant-drawer-content',
    '.el-popper[aria-hidden=false]', '.el-select-dropdown', '.el-dropdown-menu', '.el-popover',
    '.arco-trigger-popup', '.semi-popover', '.MuiPopover-paper', '.MuiMenu-paper', '.MuiPopper-root',
    'dialog[open]', '[aria-modal=true]',
  ].join(',');

  const isExplicitSubmitControl = el => {
    const tag = upperTag(el);
    if (tag === 'INPUT') return (el.type || el.getAttribute?.('type') || '').toLowerCase() === 'submit';
    if (tag === 'BUTTON') return (el.getAttribute?.('type') || '').toLowerCase() === 'submit';
    return false;
  };
  const DESTRUCTIVE_ROW_RE = /\b(delete|remove|trash|erase|revoke|drop)\b|删除|移除|清空|撤销/i;
  const MIN_VISIBLE_OPACITY = 0.08;
  const DEDUP_WRAPPER_TAGS = new Set(['DIV', 'SPAN', 'IMG', 'SVG', 'I', 'A', 'LI']);
  const STRONG_ARIA_ROLES = new Set([
    'button', 'link', 'checkbox', 'radio', 'switch', 'combobox', 'textbox', 'searchbox',
    'menuitem', 'menuitemcheckbox', 'menuitemradio', 'option', 'tab', 'treeitem',
  ]);
  const PERSISTENT_WIDGET_RE = /\b(chat|support|intercom|crisp|zendesk|drift|helpdesk|cookie|consent|toast|snackbar|fab|dock|toolbar|floating[-_]?bar)\b|客服|反馈|悬浮|助手/i;

  const PRUNE_TAGS = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'HEAD', 'META', 'LINK']);
  const SVG_INNER_TAGS = new Set(['PATH', 'DEFS', 'CLIPPATH', 'LINEARGRADIENT', 'RADIALGRADIENT', 'STOP', 'MASK', 'SYMBOL']);

  function makeElementFilter(vis) {
    return {
      acceptNode(node) {
        if (!node || node.nodeType !== 1) return NodeFilter.FILTER_SKIP;
        if (node.hasAttribute?.('data-nova-ignore') || node.hidden || node.inert) return NodeFilter.FILTER_REJECT;
        const tag = (node.tagName || '').toUpperCase();
        if (PRUNE_TAGS.has(tag) || SVG_INNER_TAGS.has(tag)) return NodeFilter.FILTER_REJECT;
        if (vis && vis.styleOf(node).display === 'none') return NodeFilter.FILTER_REJECT;
        return NodeFilter.FILTER_ACCEPT;
      },
    };
  }

  const DECORATIVE_OPAQUE_RE = /(?:^|[-_\s])(spacer|divider|separator|backdrop|scrim|mask|skeleton|placeholder|shimmer|gutter|bg|background|gradient|watermark|sentinel|observer|resize|drop[-_]?shadow|track|rail|empty|blank)(?:$|[-_\s])/i;
  const DECORATIVE_ROLE_SET = new Set(['presentation', 'none', 'separator', 'img']);
  const WIDGET_ROLE_SET = new Set(['application', 'region', 'dialog', 'alertdialog', 'form', 'group', 'grid', 'treegrid', 'listbox', 'menu', 'tabpanel', 'toolbar']);

  function isZeroScaleTransform(tr) {
    if (!tr || tr === 'none') return false;
    if (/\bscale(?:3d|x|y)?\(\s*0(?:\.0+)?(?:\s*,|\s*\))/i.test(tr)) return true;
    const m2 = tr.match(/^matrix\(\s*([^)]+)\)$/i);
    if (m2) {
      const p = m2[1].split(',').map(Number);
      if (p.length >= 4 && ((Math.abs(p[0]) < 1e-4 && Math.abs(p[1]) < 1e-4) || (Math.abs(p[2]) < 1e-4 && Math.abs(p[3]) < 1e-4))) {
        return true;
      }
    }
    const m3 = tr.match(/^matrix3d\(\s*([^)]+)\)$/i);
    if (m3) {
      const p = m3[1].split(',').map(Number);
      if (p.length >= 16) {
        const sx = Math.hypot(p[0], p[1], p[2]);
        const sy = Math.hypot(p[4], p[5], p[6]);
        if (sx < 1e-4 || sy < 1e-4) return true;
      }
    }
    return false;
  }

  function isTransparentColor(c) {
    if (!c) return true;
    const s = String(c).trim().toLowerCase();
    if (!s || s === 'transparent' || s === 'rgba(0, 0, 0, 0)') return true;
    const m = s.match(/^rgba?\([^,]+,[^,]+,[^,]+(?:,|\/)\s*([0-9.]+%?)\s*\)$/);
    if (m) {
      const raw = m[1];
      const alpha = raw.endsWith('%') ? parseFloat(raw) / 100 : parseFloat(raw);
      return Number.isFinite(alpha) && alpha <= 0.01;
    }
    return false;
  }

  function isSmallIconCandidate(el, tag, rw, rh, clsStr) {
    if (rw > 80 || rh > 80 || rw < 8 || rh < 8) return false;
    const ownShortTxt = el.childElementCount <= 1 ? compact(el.textContent || '', 12) : '';
    const isSortGlyph = ownShortTxt.length >= 1 && ownShortTxt.length <= 8 && SORT_ARROW_TEXT_RE.test(ownShortTxt);
    const hasSvg = tag === 'SVG' || Boolean(el.querySelector?.('svg'));
    const isSortClass = Boolean(clsStr && SORT_CLASS_RE.test(clsStr)) && el.childElementCount <= 2;
    if (isSortGlyph || hasSvg || isSortClass) return true;
    if (rw < 12 || rh < 12) return false;
    const hasIconChild = tag === 'I' || Boolean(el.querySelector?.('img,i'));
    const isGlyphIcon = el.childElementCount === 0 && ownShortTxt.length >= 1 && ownShortTxt.length <= 4 && ICON_GLYPH_RE.test(ownShortTxt);
    const isClassIcon = Boolean(clsStr && /\b(anticon|icon|sort|arrow|chevron|caret|toggle)\b/i.test(clsStr)) && el.childElementCount <= 2;
    return hasIconChild || isGlyphIcon || isClassIcon;
  }

  function collectRoots(metaOut = null, vis = null) {
    const out = [document];
    const filter = makeElementFilter(vis);
    const deadline = performance.now() + 15;
    const vw = innerWidth || 1, vh = innerHeight || 1;
    let customCount = 0;
    let strongOpaqueCount = 0;
    let styledOpaqueCount = 0;
    let sparseOpaqueCount = 0;
    const checkOpaqueCandidate = (n, minW, minH) => {
      if (n.getAttribute?.('aria-hidden') === 'true' || n.closest?.('[aria-hidden="true"]')) return null;
      const st = vis ? vis.styleOf(n) : getComputedStyle(n);
      if (!st || st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse') return null;
      const op = parseFloat(st.opacity);
      if (Number.isFinite(op) && op < MIN_VISIBLE_OPACITY) return null;
      if (st.pointerEvents === 'none') return null;
      if (isZeroScaleTransform(st.transform)) return null;
      const z = parseInt(st.zIndex, 10);
      if (Number.isFinite(z) && z < 0) return null;
      let vr;
      if (vis) {
        vr = vis.visibleRect(n, 'viewport');
      } else {
        const r = n.getBoundingClientRect?.();
        if (!r || r.width <= 0 || r.height <= 0) return null;
        const l = Math.max(0, r.left), t = Math.max(0, r.top), ri = Math.min(vw, r.right), b = Math.min(vh, r.bottom);
        vr = (ri > l && b > t) ? [l, t, ri, b] : null;
      }
      if (!vr) return null;
      const rw = vr[2] - vr[0], rh = vr[3] - vr[1];
      if (rw < minW || rh < minH) return null;
      if (!document.hidden && typeof document.elementFromPoint === 'function') {
        const hit = hitDeep((vr[0] + vr[2]) * 0.5, (vr[1] + vr[3]) * 0.5);
        if (!hit || (hit !== n && !containsDeep(n, hit))) return null;
      }
      return { st, rw, rh };
    };
    for (let i = 0; i < out.length && out.length < 128; i++) {
      const walker = document.createTreeWalker(out[i], NodeFilter.SHOW_ELEMENT, filter);
      let n, budget = 0;
      while ((n = walker.nextNode()) && ++budget < 4000) {
        if ((budget & 255) === 0 && performance.now() > deadline) break;
        const tag = upperTag(n);
        if (n.shadowRoot && !n.hasAttribute?.('data-nova-ignore')) {
          out.push(n.shadowRoot);
        } else if (metaOut && tag.includes('-') && !n.shadowRoot) {
          customCount++;
          if (!n.querySelector?.(INTERACTIVE_ANCESTOR) && checkOpaqueCandidate(n, 48, 24)) {
            strongOpaqueCount++;
          }
        } else if (metaOut && (tag === 'EMBED' || tag === 'OBJECT')) {
          if (checkOpaqueCandidate(n, 48, 24)) strongOpaqueCount++;
        } else if (metaOut && tag === 'CANVAS') {
          if (checkOpaqueCandidate(n, 160, 64)) {
            const roleLow = (n.getAttribute?.('role') || '').toLowerCase();
            if (roleLow === 'application' || n.childElementCount > 0) strongOpaqueCount++;
            else sparseOpaqueCount++;
          }
        } else if (metaOut && !n.shadowRoot && n.childElementCount === 0 && /^(DIV|SECTION|ARTICLE|MAIN|ASIDE)$/.test(tag)) {
          // Standard HTML elements can host Closed Shadow DOM (empty light children yet visible exposed box).
          // Reject hidden, transparent, decorative, zero-area, or behind-Light-DOM containers so ordinary
          // SPA pages with rich Light DOM controls do not trigger full CDP AXTree walks on every frame.
          if (!(n.textContent || '').trim()) {
            const roleLow = (n.getAttribute?.('role') || '').toLowerCase();
            if (DECORATIVE_ROLE_SET.has(roleLow)) continue;
            const info = checkOpaqueCandidate(n, 160, 64);
            if (!info) continue;
            const { st, rw, rh } = info;
            const hasWidgetHint = WIDGET_ROLE_SET.has(roleLow) || n.hasAttribute?.('tabindex');
            const hintStr = `${elementClassStr(n)} ${n.id || ''}`;
            if (DECORATIVE_OPAQUE_RE.test(hintStr) && !hasWidgetHint) continue;
            if ((st.position === 'fixed' || st.position === 'absolute') && rw * rh >= vw * vh * 0.6 && !hasWidgetHint) continue;
            if (hasWidgetHint) {
              strongOpaqueCount++;
              continue;
            }
            const transparentBg = isTransparentColor(st.backgroundColor);
            const hasBgImage = Boolean(st.backgroundImage && st.backgroundImage !== 'none');
            const hasBorder = (parseFloat(st.borderTopWidth) > 0 && st.borderTopStyle !== 'none')
              || (parseFloat(st.borderBottomWidth) > 0 && st.borderBottomStyle !== 'none')
              || (parseFloat(st.borderLeftWidth) > 0 && st.borderLeftStyle !== 'none')
              || (parseFloat(st.borderRightWidth) > 0 && st.borderRightStyle !== 'none');
            const hasShadow = Boolean(st.boxShadow && st.boxShadow !== 'none');
            if (hasBgImage && !hasBorder && !hasShadow) continue;
            if (hasShadow || (hasBorder && !transparentBg)) styledOpaqueCount++;
            else sparseOpaqueCount++;
          }
        }
      }
    }
    if (metaOut) {
      metaOut.hasCustomElements = customCount > 0;
      metaOut.strongOpaqueCount = strongOpaqueCount;
      metaOut.styledOpaqueCount = styledOpaqueCount;
      metaOut.sparseOpaqueCount = sparseOpaqueCount;
      metaOut.hasOpaqueContainers = strongOpaqueCount > 0 || styledOpaqueCount > 0 || sparseOpaqueCount > 0;
    }
    return out;
  }

  function createVisHelper(vw, vh) {
    const styleCache = new WeakMap();
    const rectCache = new WeakMap();
    const ancCache = new WeakMap();
    const opCache = new WeakMap();
    const layoutVisCache = new WeakMap();

    const styleOf = el => {
      let s = styleCache.get(el);
      if (!s) { s = getComputedStyle(el); styleCache.set(el, s); }
      return s;
    };

    const rectOf = el => {
      let r = rectCache.get(el);
      if (!r) { r = el.getBoundingClientRect(); rectCache.set(el, r); }
      return r;
    };

    const ownOpacity = el => {
      if (!el || el.nodeType !== 1) return 1;
      const raw = parseFloat(styleOf(el).opacity);
      return Number.isFinite(raw) ? clamp(raw, 0, 1) : 1;
    };

    const ancestorOpacity = el => {
      if (!el || el === document.documentElement) return 1;
      if (opCache.has(el)) return opCache.get(el);
      const pOp = ancestorOpacity(parentOf(el));
      const eff = pOp <= 0 ? 0 : pOp * ownOpacity(el);
      opCache.set(el, eff);
      return eff;
    };

    const isHiddenClipPath = st => Boolean(
      st.clipPath && /inset\(\s*100%|inset\(\s*50%|rect\(\s*0(px)?\s*,\s*0(px)?/i.test(st.clipPath)
    );

    const ancestorClip = el => {
      if (!el || el === document.documentElement) return [0, 0, vw, vh];
      if (ancCache.has(el)) return ancCache.get(el);
      const pClip = ancestorClip(parentOf(el));
      if (!pClip) { ancCache.set(el, null); return null; }
      const st = styleOf(el);
      if (st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse'
          || ownOpacity(el) < MIN_VISIBLE_OPACITY || ancestorOpacity(el) < MIN_VISIBLE_OPACITY
          || el.inert || isHiddenClipPath(st) || isZeroScaleTransform(st.transform)) {
        ancCache.set(el, null);
        return null;
      }
      let out = pClip;
      if (el !== document.body && /hidden|clip|scroll|auto/.test(`${st.overflow} ${st.overflowX} ${st.overflowY}`)) {
        const r = rectOf(el);
        const l = Math.max(pClip[0], r.left);
        const t = Math.max(pClip[1], r.top);
        const ri = Math.min(pClip[2], r.right);
        const b = Math.min(pClip[3], r.bottom);
        if (ri - l < 2 || b - t < 2) { ancCache.set(el, null); return null; }
        out = [l, t, ri, b];
      }
      ancCache.set(el, out);
      return out;
    };

    const isAncestorLayoutVisible = el => {
      if (!el || el === document.documentElement) return true;
      if (layoutVisCache.has(el)) return layoutVisCache.get(el);
      if (!isAncestorLayoutVisible(parentOf(el))) {
        layoutVisCache.set(el, false);
        return false;
      }
      const st = styleOf(el);
      if (st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse'
          || el.inert || el.hidden || el.getAttribute?.('aria-hidden') === 'true'
          || ownOpacity(el) < MIN_VISIBLE_OPACITY || ancestorOpacity(el) < MIN_VISIBLE_OPACITY
          || isHiddenClipPath(st) || isZeroScaleTransform(st.transform)) {
        layoutVisCache.set(el, false);
        return false;
      }
      if (el !== document.body && /\b(hidden|clip)\b/.test(`${st.overflow} ${st.overflowX} ${st.overflowY}`)) {
        const ar = rectOf(el);
        if (ar.width < 2 || ar.height < 2) {
          layoutVisCache.set(el, false);
          return false;
        }
      }
      layoutVisCache.set(el, true);
      return true;
    };

    const isLayoutVisible = el => {
      if (!el || el.nodeType !== 1 || !el.isConnected) return false;
      const st = styleOf(el);
      if (st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse'
          || el.inert || el.hidden || el.getAttribute?.('aria-hidden') === 'true'
          || isHiddenClipPath(st) || isZeroScaleTransform(st.transform)) {
        return false;
      }
      if (!isAncestorLayoutVisible(parentOf(el))) return false;
      const eff = ownOpacity(el) * ancestorOpacity(parentOf(el));
      if (eff < MIN_VISIBLE_OPACITY) return false;
      const r = rectOf(el);
      return r.width >= 2 && r.height >= 2;
    };

    const visibleRect = (el, scope) => {
      const st = styleOf(el);
      if (st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse' || el.inert || isZeroScaleTransform(st.transform)) return null;
      const checkable = el.tagName === 'INPUT' && (el.type === 'checkbox' || el.type === 'radio');
      const isFileInput = el.tagName === 'INPUT' && el.type === 'file';
      const allowLowOwnOpacity = checkable || isFileInput;
      const isDisabledSemantic = Boolean(el.disabled || el.matches?.(':disabled') || el.getAttribute?.('aria-disabled') === 'true')
        && (el.tagName === 'BUTTON' || el.tagName === 'INPUT' || el.getAttribute?.('role') === 'button');
      const r = rectOf(el);
      const selfOp = ownOpacity(el);
      const visuallyHiddenCheckable = checkable && (
        r.width < 2 || r.height < 2 || selfOp < MIN_VISIBLE_OPACITY || isHiddenClipPath(st)
        || (r.width <= 2 && r.height <= 2)
      );
      if (visuallyHiddenCheckable) {
        const assocLabel = el.closest('label') || el.labels?.[0] || null;
        if (assocLabel && assocLabel !== el) {
          const lst = styleOf(assocLabel);
          if (lst.display !== 'none' && lst.visibility !== 'hidden' && lst.visibility !== 'collapse'
              && ownOpacity(assocLabel) * ancestorOpacity(parentOf(assocLabel)) >= MIN_VISIBLE_OPACITY
              && !assocLabel.inert) {
            const lr = rectOf(assocLabel);
            if (lr.width >= 8 && lr.height >= 8 && lr.width <= 480 && lr.height <= 72) {
              const lClip = ancestorClip(parentOf(assocLabel));
              if (!lClip) return null;
              if (scope === 'all') return [lr.left, lr.top, lr.right, lr.bottom];
              const l = Math.max(lClip[0], lr.left);
              const t = Math.max(lClip[1], lr.top);
              const ri = Math.min(lClip[2], lr.right);
              const b = Math.min(lClip[3], lr.bottom);
              if (ri - l >= 2 && b - t >= 2) return [l, t, ri, b];
            }
          }
        }
        return null;
      }
      if (r.width < 2 || r.height < 2) return null;
      const parentEffOp = ancestorOpacity(parentOf(el));
      if (parentEffOp < MIN_VISIBLE_OPACITY) return null;
      if (!allowLowOwnOpacity && selfOp * parentEffOp < MIN_VISIBLE_OPACITY) return null;
      if (st.pointerEvents === 'none' && !allowLowOwnOpacity && !isDisabledSemantic) return null;
      const clip = ancestorClip(parentOf(el));
      if (!clip) return null;
      if (scope === 'all') {
        return [r.left, r.top, r.right, r.bottom];
      }
      const l = Math.max(clip[0], r.left);
      const t = Math.max(clip[1], r.top);
      const ri = Math.min(clip[2], r.right);
      const b = Math.min(clip[3], r.bottom);
      if (ri - l < 2 || b - t < 2) return null;
      return [l, t, ri, b];
    };

    const isNestedControlHit = (el, hit) => {
      const elRole = el.getAttribute?.('role') || '';
      const isCompositeInput = elRole === 'combobox' || elRole === 'searchbox' || elRole === 'textbox';
      for (let n = hit; n && n !== el; n = parentOf(n)) {
        if (n.matches?.(NESTED_CONTROL) && !(el.tagName === 'LABEL' && n === el.control)) {
          if (isCompositeInput && (n.tagName === 'INPUT' || n.tagName === 'TEXTAREA')) continue;
          return true;
        }
      }
      return false;
    };

    const findClickablePoint = (el, clip, { checkable = false, isDisabledSemantic = false, fast = false } = {}) => {
      if (!clip) return null;
      const r = rectOf(el);
      const assocLabel = checkable ? (el.closest('label') || el.labels?.[0] || null) : null;
      const rectSource = (checkable && (r.width < 2 || r.height < 2) && assocLabel) ? assocLabel : el;
      const srcRect = rectOf(rectSource);
      const lblFallback = checkable
        ? (assocLabel || (el.parentElement && rectOf(el.parentElement).height <= 64 ? el.parentElement : null))
        : null;

      const checkHitAt = (px, py) => {
        const hit = hitDeep(px, py);
        if (!hit) return document.hidden ? { x: px, y: py } : null;
        if (hit === el) return { x: px, y: py };
        if (containsDeep(el, hit)) {
          return isNestedControlHit(el, hit) ? null : { x: px, y: py };
        }
        if (lblFallback && containsDeep(lblFallback, hit)) return { x: px, y: py };
        if (isDisabledSemantic && fast && containsDeep(hit, el)) return { x: px, y: py };
        return null;
      };

      // Fast lazy center probe on cached bounding rect (~92% hit rate, avoids getClientRects() layout cost).
      if (srcRect.width >= 2 && srcRect.height >= 2) {
        const cl = Math.max(clip[0], srcRect.left);
        const ct = Math.max(clip[1], srcRect.top);
        const cri = Math.min(clip[2], srcRect.right);
        const cb = Math.min(clip[3], srcRect.bottom);
        if (cri - cl >= 2 && cb - ct >= 2) {
          const midHit = checkHitAt((cl + cri) * 0.5, (ct + cb) * 0.5);
          if (midHit) return midHit;
        }
      }

      const rawRects = Array.from(rectSource.getClientRects()).filter(q => q.width >= 2 && q.height >= 2);
      const list = rawRects.length
        ? rawRects.sort((a, b) => b.width * b.height - a.width * a.height)
        : (srcRect.width >= 2 && srcRect.height >= 2 ? [srcRect] : []);
      const probes = fast
        ? [[0.5, 0.5], [0.22, 0.5], [0.78, 0.5], [0.5, 0.25], [0.5, 0.75]]
        : [[0.5, 0.5], [0.25, 0.5], [0.75, 0.5], [0.5, 0.25], [0.5, 0.75], [0.15, 0.5], [0.85, 0.5], [0.25, 0.25], [0.75, 0.75]];
      const maxRects = fast ? 3 : 6;

      for (const q of list.slice(0, maxRects)) {
        const l = Math.max(clip[0], q.left);
        const t = Math.max(clip[1], q.top);
        const ri = Math.min(clip[2], q.right);
        const b = Math.min(clip[3], q.bottom);
        const w = ri - l, h = b - t;
        if (w < 2 || h < 2) continue;
        const pts = w > 18 ? probes : [[0.5, 0.5]];
        for (const [u, v] of pts) {
          const hitPt = checkHitAt(l + w * u, t + h * v);
          if (hitPt) return hitPt;
        }
      }
      return null;
    };

    return { styleOf, rectOf, ancestorClip, isLayoutVisible, visibleRect, findClickablePoint };
  }

  // -------------------- Universal Floating Overlay / Popover Detection --------------------
  // Works for ANY CSS framework (CSS Modules, Tailwind, Emotion, AntD, Element, Radix, custom portals)
  // regardless of DOM nesting depth or class naming!
  function effectiveZ(el, styleOf) {
    let best = 0;
    for (let n = el, d = 0; n && n !== document.documentElement && d < 8; n = parentOf(n), d++) {
      const st = styleOf(n);
      const z = parseInt(st.zIndex, 10);
      if (Number.isFinite(z) && z > best) best = z;
    }
    return best;
  }

  const POPOVER_CLASS_RE = /(?:^|[-_\s])(popover|dropdown|popper|popup|modal|dialog|drawer|select-dropdown|picker-dropdown|cascader|menu-panel|overlay-panel)(?:$|[-_\s])/i;
  const CLOSE_TEXT_RE = /^(?:×|✕|✖|╳|⨯|x|close|dismiss|关闭)$/i;
  const PASSIVE_DISMISS_TEXT_RE = /^(?:×|✕|✖|╳|⨯|x|close|dismiss|got it|ok,?\s*got it|i understand|关闭|知道了|不再提示)$/i;
  const CLOSE_ATTR_RE = /(?:^|[-_\s])(close|dismiss|modal[-_]?close|drawer[-_]?close|popover[-_]?close|tooltip[-_]?close|dialog[-_]?close|alert[-_]?close|banner[-_]?close|notification[-_]?close|toast[-_]?close|anticon[-_]?close|icon[-_]?close|close[-_]?btn|close[-_]?icon|btn[-_]?close)(?:$|[-_\s])|关闭/i;
  const CLOSE_EXCLUDE_ATTR_RE = /(?:^|[-_\s])(clear|reset|remove|delete|deselect|unselect|tag|tags|chip|chips|pill|pills|badge|token|selection[-_]?item|selected[-_]?item|multi[-_]?value|filter[-_]?chip|filter[-_]?tag|tag[-_]?close|chip[-_]?close|remove[-_]?tag|remove[-_]?chip|remove[-_]?item|clear[-_]?icon|clear[-_]?btn|input[-_]?clear|search[-_]?clear|allow[-_]?clear)(?:$|[-_\s])|ant-tag|ant-select-selection-item|ant-input-clear-icon|MuiChip|el-tag|arco-tag|semi-tag|清空|清除|移除|删除/i;
  const PASSIVE_INFO_ICON_RE = /(?:^|[-_\s])(info|help|question|hint|tip|warning|alert|notice|anticon-info|icon-info)(?:$|[-_\s])/i;
  const PASSIVE_CLOSE_INFO_EXCLUDE_RE = /(?:^|[-_\s])(info|information|help|question|anticon[-_]?info|icon[-_]?info)(?:$|[-_\s])|info[-_]?icon|help[-_]?icon|question[-_]?icon|info[-_]?circle|help[-_]?circle|question[-_]?circle/i;
  const ROW_OR_OPTION_SELECTOR = 'li,[role=option],[role=menuitem],[role=menuitemcheckbox],[role=menuitemradio],[role=tab],[role=treeitem],[role=row],tr';
  const OVERLAY_INPUT_SELECTOR = 'input:not([type=hidden]):not([type=button]):not([type=submit]):not([type=reset]),textarea,select,[contenteditable]:not([contenteditable=false]),[role=textbox],[role=searchbox],[role=combobox],[role=checkbox],[role=radio],[role=switch],[role=slider],[role=spinbutton]';
  const OVERLAY_EDITABLE_INPUT_SELECTOR = 'input:not([type=hidden]):not([type=button]):not([type=submit]):not([type=reset]):not([type=checkbox]):not([type=radio]),textarea,[role=textbox],[role=searchbox],[role=combobox],[contenteditable]:not([contenteditable=false])';
  const OVERLAY_OPTION_SELECTOR = 'li,[role=option],[role=menuitem],[role=menuitemcheckbox],[role=menuitemradio],[role=tab],[role=treeitem]';

  function elementHintStr(el) {
    if (!el || el.nodeType !== 1) return '';
    return [
      el.id || '',
      elementClassStr(el),
      el.getAttribute?.('aria-label') || '',
      el.getAttribute?.('title') || '',
      el.getAttribute?.('data-testid') || '',
      el.getAttribute?.('data-icon') || '',
    ].join(' ');
  }

  function compareDomOrder(a, b) {
    if (a === b) return 0;
    if (typeof a?.compareDocumentPosition === 'function') {
      const pos = a.compareDocumentPosition(b);
      if (pos & 4) return -1; // a precedes b (b is later in DOM)
      if (pos & 2) return 1;  // a follows b (a is later in DOM)
    }
    const chainOf = (el) => {
      const arr = [];
      for (let n = el; n; n = parentOf(n)) arr.push(n);
      return arr.reverse();
    };
    const ca = chainOf(a), cb = chainOf(b);
    const len = Math.min(ca.length, cb.length);
    for (let i = 0; i < len; i++) {
      if (ca[i] !== cb[i]) {
        const p = i > 0 ? ca[i - 1] : null;
        const kids = p?.children ? Array.from(p.children) : [];
        const ia = kids.indexOf(ca[i]), ib = kids.indexOf(cb[i]);
        if (ia !== -1 && ib !== -1) return ia - ib;
        break;
      }
    }
    return ca.length - cb.length;
  }

  function hasVisualOverlaySurface(el, styleOf, rectOf, zNum) {
    const checkNode = (node) => {
      if (!node || node.nodeType !== 1) return false;
      const st = styleOf(node);
      const hasShadow = Boolean(st.boxShadow && st.boxShadow !== 'none');
      const hasBg = Boolean(st.backgroundColor && st.backgroundColor !== 'rgba(0, 0, 0, 0)' && st.backgroundColor !== 'transparent');
      const hasBorder = parseFloat(st.borderTopWidth) > 0 || parseFloat(st.borderBottomWidth) > 0;
      if (hasShadow || (hasBg && hasBorder)) return true;
      if (hasBg && zNum >= 10) return true;
      const cls = `${typeof node.className === 'string' ? node.className : ''} ${node.id || ''}`;
      if (hasBg && POPOVER_CLASS_RE.test(cls)) return true;
      return false;
    };
    if (checkNode(el)) return true;
    // AntD / Radix / Popper / MUI frequently mount a transparent `position: fixed|absolute; z-index: 1000+`
    // positioning shell around an inner card panel carrying the background + box-shadow.
    const er = rectOf(el);
    const eArea = Math.max(1, er.width * er.height);
    const queue = Array.from(el.children || []).slice(0, 6);
    for (let depth = 0; depth < 2 && queue.length; depth++) {
      const level = queue.splice(0);
      for (const child of level) {
        if (!child || isIgnored(child)) continue;
        const cr = rectOf(child);
        if (cr.width * cr.height >= eArea * 0.3 && checkNode(child)) return true;
        if (depth === 0 && child.children?.length) {
          for (let i = 0; i < Math.min(4, child.children.length); i++) queue.push(child.children[i]);
        }
      }
    }
    return false;
  }

  function ancInSet(el, set, stopAt) {
    for (let n = parentOf(el); n && n !== stopAt; n = parentOf(n)) {
      if (set.has(n)) return true;
    }
    return false;
  }

  function collectControlHintStr(el) {
    const parts = [elementHintStr(el)];
    if (typeof el?.querySelectorAll === 'function') {
      const desc = el.querySelectorAll('svg,i,span');
      for (let i = 0; i < Math.min(4, desc.length); i++) {
        parts.push(elementHintStr(desc[i]));
      }
    }
    return parts.join(' ');
  }

  function visibleControlText(el, max = 28) {
    if (!el || el.nodeType !== 1) return '';
    if (upperTag(el) === 'SVG') {
      const txtEl = el.querySelector?.('text');
      return txtEl ? compact(txtEl.textContent || '', max) : '';
    }
    const raw = typeof el.innerText === 'string' ? el.innerText : (el.textContent || '');
    if (!compact(raw, max)) return '';
    if (el.innerText === el.textContent && el.querySelector?.('svg')) {
      let stripped = raw;
      for (const meta of el.querySelectorAll('title,desc,style,metadata')) {
        const mt = meta?.textContent;
        if (mt) stripped = stripped.split(mt).join(' ');
      }
      return compact(stripped, max);
    }
    return compact(raw, max);
  }

  function svgTitleOf(el) {
    const svgEl = upperTag(el) === 'SVG' ? el : el?.querySelector?.('svg');
    return svgEl?.querySelector?.('title')?.textContent || '';
  }

  function isOverlayCloseLikeControl(el, overlayEl, overlayRect, vis, isTooltipRole = false) {
    if (!el || el.nodeType !== 1 || el === overlayEl) return false;
    let vr = vis.visibleRect(el, 'viewport');
    if (!vr) return false;
    let w = vr[2] - vr[0], h = vr[3] - vr[1];
    const ownText = visibleControlText(el, 28);
    if (ownText) {
      if (!PASSIVE_DISMISS_TEXT_RE.test(ownText)) return false;
      return w <= 120 && h <= 44;
    }
    const tag = upperTag(el);
    // Unlabeled <i>/<span>/<button> stretched along a flex axis (e.g. 16x70) wrapping a single
    // compact <svg>/<i> glyph (<=32x32): measure the inner glyph's rect/center instead of rejecting.
    if ((w > 48 || h > 44) && (w <= 48 || h <= 48) && (tag === 'I' || tag === 'SPAN' || tag === 'BUTTON')) {
      const childEls = Array.from(el.children || []).filter(c => c && c.nodeType === 1 && !isIgnored(c));
      if (childEls.length === 1) {
        const cTag = upperTag(childEls[0]);
        if (cTag === 'SVG' || cTag === 'I') {
          const cvr = vis.visibleRect(childEls[0], 'viewport');
          if (cvr) {
            const cw = cvr[2] - cvr[0], ch = cvr[3] - cvr[1];
            if (cw > 0 && ch > 0 && cw <= 32 && ch <= 32) {
              vr = cvr;
              w = cw;
              h = ch;
            }
          }
        }
      }
    }
    if (w > 48 || h > 44) return false;
    const hint = collectControlHintStr(el);
    const svgTitle = svgTitleOf(el);
    if (CLOSE_EXCLUDE_ATTR_RE.test(hint) || (svgTitle && CLOSE_EXCLUDE_ATTR_RE.test(svgTitle))) return false;
    if (CLOSE_ATTR_RE.test(hint) || (svgTitle && CLOSE_ATTR_RE.test(svgTitle))) return true;
    // Unlabeled tiny icon in top-right corner of overlay (e.g., CSS-module SVG/<i> close icon)
    const [ol, ot, ow, oh] = overlayRect;
    const cx = (vr[0] + vr[2]) * 0.5, cy = (vr[1] + vr[3]) * 0.5;
    const nearTopRight = cx >= ol + ow * 0.68
      && (ol + ow - cx) <= Math.min(56, Math.max(36, ow * 0.25))
      && (cy - ot) <= Math.min(48, Math.max(36, oh * 0.55));
    const role = (el.getAttribute?.('role') || '').toLowerCase();
    return nearTopRight && (
      tag === 'SVG'
      || tag === 'I'
      || Boolean(el.querySelector?.('svg,i'))
      || (isTooltipRole && w <= 36 && h <= 36 && (tag === 'BUTTON' || role === 'button'))
    );
  }

  function analyzeOverlayContent(el, vis, vr, roleLow) {
    const overlayRect = [vr[0], vr[1], vr[2] - vr[0], vr[3] - vr[1]];
    const tag = upperTag(el);
    const isDialogOrModal = roleLow === 'dialog' || roleLow === 'alertdialog' || tag === 'DIALOG' || el.getAttribute('aria-modal') === 'true';
    const isMenuRole = roleLow === 'menu' || roleLow === 'listbox' || roleLow === 'combobox' || roleLow === 'tree';
    const isTooltipRole = roleLow === 'tooltip' || roleLow === 'status';

    let inputCount = 0;
    let optionCount = 0;
    let clickableOptionCount = 0;
    let confirmCount = 0;
    let actionCount = 0;
    let closeOrInfoCount = 0;
    let totalClickable = 0;
    const countedControls = new Set();

    const walker = document.createTreeWalker(el, NodeFilter.SHOW_ELEMENT, makeElementFilter(vis));
    let n, budget = 0;
    while ((n = walker.nextNode()) && ++budget < 220) {
      if (isIgnored(n)) continue;
      const nvr = vis.visibleRect(n, 'viewport');
      if (!nvr) continue;
      const ntag = upperTag(n);
      const nRole = (n.getAttribute?.('role') || '').toLowerCase();
      const nSt = vis.styleOf(n);

      if (n.matches?.(OVERLAY_INPUT_SELECTOR)) {
        inputCount++;
        totalClickable++;
        countedControls.add(n);
        continue;
      }
      if (n.matches?.(OVERLAY_OPTION_SELECTOR)) {
        const isAriaOption = ntag !== 'LI';
        const hasInteractive = nSt.cursor === 'pointer' || hasInteractiveHandler(n)
          || Boolean(n.querySelector?.('input,button,a[href],[role=button],[role=checkbox],[role=radio]'));
        const txt = compact(n.innerText || n.textContent || '', 80);
        const isCompactListChoice = ntag === 'LI' && txt.length > 0 && txt.length <= 48 && (nvr[3] - nvr[1]) <= 64;
        if (isAriaOption || hasInteractive || isCompactListChoice) {
          optionCount++;
          if (isAriaOption || hasInteractive) clickableOptionCount++;
          totalClickable++;
          countedControls.add(n);
        }
        continue;
      }

      const isBtnLike = ntag === 'BUTTON' || ntag === 'A' || nRole === 'button' || nRole === 'link'
        || (ntag === 'INPUT' && (n.type === 'button' || n.type === 'submit' || n.type === 'reset'));
      const clickable = isBtnLike || hasInteractiveHandler(n) || nSt.cursor === 'pointer';
      if (!clickable) continue;
      if (ancInSet(n, countedControls, el)) continue;
      if ((ntag === 'DIV' || ntag === 'SPAN') && !nRole && n.querySelector?.('input,button,a[href],select,textarea,[role=button],[role=option],[role=menuitem],[role=checkbox],[role=radio],li')) {
        continue;
      }

      const disabled = Boolean(n.disabled || n.matches?.(':disabled') || n.getAttribute?.('aria-disabled') === 'true' || n.closest?.('[aria-disabled="true"]'));
      if (!disabled && isExplicitSubmitControl(n)) {
        confirmCount++;
        actionCount++;
        totalClickable++;
        countedControls.add(n);
        continue;
      }

      const nw = nvr[2] - nvr[0], nh = nvr[3] - nvr[1];
      const ownTxt = visibleControlText(n, 28);
      const isInfoIcon = nw <= 44 && nh <= 44 && (!ownTxt || /^[i?!ⓘℹ]$/i.test(ownTxt)) && PASSIVE_INFO_ICON_RE.test(elementHintStr(n));
      if (isInfoIcon || isOverlayCloseLikeControl(n, el, overlayRect, vis, isTooltipRole)) {
        closeOrInfoCount++;
        totalClickable++;
        countedControls.add(n);
        continue;
      }

      actionCount++;
      totalClickable++;
      countedControls.add(n);
    }

    const interactiveCount = inputCount + optionCount + confirmCount + actionCount;
    const hasText = Boolean((el.innerText || el.textContent || '').trim());
    let isInteractive = false;
    if (isDialogOrModal) {
      isInteractive = true;
    } else if (isMenuRole) {
      isInteractive = totalClickable > 0 || hasText;
    } else if (isTooltipRole) {
      isInteractive = inputCount > 0 || confirmCount > 0 || clickableOptionCount >= 2;
    } else {
      isInteractive = interactiveCount > 0;
    }

    const isCompactDropdown = isDialogOrModal || isMenuRole || optionCount >= 2 || inputCount >= 1 || actionCount >= 2;
    const hasAnyContent = isInteractive || totalClickable > 0 || (isTooltipRole && hasText);
    return {
      isInteractive,
      tier: isInteractive ? 1 : 0,
      interactiveCount,
      optionCount,
      inputCount,
      confirmCount,
      closeOrInfoCount,
      isCompactDropdown,
      hasAnyContent,
    };
  }

  function findOverlayClosePoint(overlayEl, overlayRect, vis, isPassiveOverlay = false) {
    if (!overlayEl || !Array.isArray(overlayRect) || overlayRect.length !== 4) return null;
    const [ol, ot, ow, oh] = overlayRect;
    if (ow < 60 || oh < 40) return null;
    const or = ol + ow;
    const maxDistRight = Math.min(56, Math.max(36, ow * 0.25));
    const maxDistTop = Math.min(48, Math.max(36, oh * 0.55));

    const inputRects = [];
    for (const inp of overlayEl.querySelectorAll(OVERLAY_EDITABLE_INPUT_SELECTOR)) {
      if (isIgnored(inp)) continue;
      const ir = vis.visibleRect(inp, 'viewport');
      if (ir) inputRects.push(ir);
    }

    const isExcludedCloseTarget = (el, vr) => {
      const cy = (vr[1] + vr[3]) * 0.5;
      for (let n = el; n && n !== overlayEl; n = parentOf(n)) {
        if (isIgnored(n)) return true;
        const ntag = upperTag(n);
        if (ntag === 'INPUT' || ntag === 'TEXTAREA' || ntag === 'SELECT' || ntag === 'LABEL') return true;
        if (n.matches?.(ROW_OR_OPTION_SELECTOR)) return true;
        const nRole = (n.getAttribute?.('role') || '').toLowerCase();
        if (nRole === 'checkbox' || nRole === 'radio' || nRole === 'switch') return true;
        if (CLOSE_EXCLUDE_ATTR_RE.test(elementHintStr(n))) return true;
      }
      for (let p = el.parentElement, d = 0; p && p !== overlayEl && d < 3; p = p.parentElement, d++) {
        const pr = vis.rectOf(p);
        if (pr.height <= 64 && pr.width <= 560 && p.querySelector?.(OVERLAY_EDITABLE_INPUT_SELECTOR)) {
          return true;
        }
      }
      for (const ir of inputRects) {
        const inputCy = (ir[1] + ir[3]) * 0.5;
        if (Math.abs(cy - inputCy) <= 18 && vr[0] >= ir[0] - 4 && vr[0] <= ir[2] + 8 && vr[2] <= ir[2] + 28) {
          return true;
        }
      }
      const elTxt = compact(el.innerText || el.textContent || '', 24);
      for (let p = el.parentElement, d = 0; p && p !== overlayEl && d < 2; p = p.parentElement, d++) {
        const pr = vis.rectOf(p);
        if (pr.width > 0 && pr.height > 0 && pr.width <= 320 && pr.height <= 44 && pr.width < ow * 0.72) {
          const pTag = upperTag(p);
          if (/^H[1-6]$/.test(pTag)) continue;
          const pHint = `${elementClassStr(p)} ${p.id || ''}`;
          if (/(?:^|[-_\s])(header|title|heading)(?:$|[-_\s])/i.test(pHint)) continue;
          const rawPt = compact(p.innerText || p.textContent || '', 80);
          const stripped = elTxt ? compact(rawPt.split(elTxt).join(' '), 64) : rawPt;
          if (stripped.length > 0 && !CLOSE_TEXT_RE.test(stripped)) {
            return true;
          }
        }
      }
      return false;
    };

    const hasPassiveInfoHint = (el, hint, svgTitle) => {
      if (PASSIVE_CLOSE_INFO_EXCLUDE_RE.test(hint) || (svgTitle && PASSIVE_CLOSE_INFO_EXCLUDE_RE.test(svgTitle))) {
        return true;
      }
      for (let p = parentOf(el), d = 0; p && p !== overlayEl && d < 3; p = parentOf(p), d++) {
        const pr = vis.rectOf(p);
        if (pr.width > 0 && pr.height > 0 && pr.width <= 48 && pr.height <= 44) {
          if (PASSIVE_CLOSE_INFO_EXCLUDE_RE.test(elementHintStr(p))) return true;
        }
      }
      return false;
    };

    const explicitCandidates = [];
    const passiveCornerIcons = [];
    const walker = document.createTreeWalker(overlayEl, NodeFilter.SHOW_ELEMENT, makeElementFilter(vis));
    let n, budget = 0;
    while ((n = walker.nextNode()) && ++budget < 240) {
      if (isIgnored(n)) continue;
      const disabled = Boolean(n.disabled || n.matches?.(':disabled') || n.getAttribute?.('aria-disabled') === 'true' || n.closest?.('[aria-disabled="true"]'));
      if (disabled) continue;
      const tag = upperTag(n);
      const role = (n.getAttribute?.('role') || '').toLowerCase();
      const st = vis.styleOf(n);
      const isSafeLink = tag === 'A' && (!n.getAttribute?.('href') || /^(?:#|javascript:)/i.test(n.getAttribute('href').trim()));
      const clickable = tag === 'BUTTON' || isSafeLink || role === 'button' || hasInteractiveHandler(n) || st.cursor === 'pointer';
      // On passive tooltips/info banners (`tier === 0 && interactiveCount === 0`), allow unlabeled
      // inline `<svg>` / `<i>` icons even when delegated click handlers omit `cursor: pointer`.
      const isPassiveIconTag = isPassiveOverlay && (tag === 'SVG' || tag === 'I');
      if (!clickable && !isPassiveIconTag) continue;
      const vr = vis.visibleRect(n, 'viewport');
      if (!vr) continue;
      const w = vr[2] - vr[0], h = vr[3] - vr[1];
      if (w < 8 || h < 8 || w > 48 || h > 44) continue;
      const cx = (vr[0] + vr[2]) * 0.5, cy = (vr[1] + vr[3]) * 0.5;
      const distRight = or - cx;
      const distTop = cy - ot;
      if (cx < ol + ow * 0.68 || distRight < 0 || distRight > maxDistRight || distTop < 0 || distTop > maxDistTop) {
        continue;
      }
      const ownText = visibleControlText(n, 28);
      if (ownText && !CLOSE_TEXT_RE.test(ownText)) continue;
      if (isExcludedCloseTarget(n, vr)) continue;

      const hint = collectControlHintStr(n);
      const svgTitle = svgTitleOf(n);
      if (CLOSE_EXCLUDE_ATTR_RE.test(hint) || (svgTitle && CLOSE_EXCLUDE_ATTR_RE.test(svgTitle))) continue;
      const hasExplicitClose = Boolean(
        (ownText && CLOSE_TEXT_RE.test(ownText))
        || CLOSE_ATTR_RE.test(hint)
        || (svgTitle && CLOSE_ATTR_RE.test(svgTitle))
      );
      if (hasExplicitClose && (clickable || isPassiveIconTag)) {
        explicitCandidates.push({ el: n, vr, cx, cy, distRight, distTop, isBtn: tag === 'BUTTON' || role === 'button' });
      } else if (
        isPassiveOverlay
        && !ownText
        && w <= 36
        && h <= 36
        && distRight <= 40
        && distTop <= 40
        && !hasPassiveInfoHint(n, hint, svgTitle)
        && (tag === 'SVG' || tag === 'I' || tag === 'BUTTON' || role === 'button' || st.cursor === 'pointer' || Boolean(n.querySelector?.('svg,i')))
      ) {
        passiveCornerIcons.push({ el: n, vr, cx, cy, distRight, distTop, isBtn: tag === 'BUTTON' || role === 'button' });
      }
    }

    const pickFrom = (arr) => {
      if (!arr.length) return null;
      const outer = arr.filter(c => !arr.some(o => o !== c && containsDeep(o.el, c.el)));
      if (arr === passiveCornerIcons && outer.length !== 1) return null;
      outer.sort((a, b) => (Number(b.isBtn) - Number(a.isBtn)) || ((a.distRight + a.distTop) - (b.distRight + b.distTop)));
      for (const c of outer) {
        const hitPt = vis.findClickablePoint(c.el, c.vr, { fast: true });
        if (hitPt) return [Math.round(hitPt.x), Math.round(hitPt.y)];
        const inner = arr
          .filter(x => x !== c && containsDeep(c.el, x.el))
          .sort((a, b) => Number(b.isBtn) - Number(a.isBtn));
        for (const ic of inner) {
          const iPt = vis.findClickablePoint(ic.el, ic.vr, { fast: true });
          if (iPt) return [Math.round(iPt.x), Math.round(iPt.y)];
        }
      }
      return null;
    };

    return pickFrom(explicitCandidates) || pickFrom(passiveCornerIcons);
  }

  function isClosingOrNonBlockingOverlay(el, styleOf) {
    if (!el || el.nodeType !== 1) return true;
    let effOpacity = 1;
    for (let n = el, d = 0; n && n !== document.body && n !== document.documentElement && d < 8; n = parentOf(n), d++) {
      if (n.getAttribute?.('aria-hidden') === 'true' || n.getAttribute?.('data-state') === 'closed' || n.inert || n.hidden) {
        return true;
      }
      const st = styleOf(n);
      if (st.display === 'none') return true;
      // `pointer-events` and `visibility` are CSS-inherited: check only at `d === 0` so an open
      // `pointer-events: auto` / `visibility: visible` dialog inside a `pointer-events: none`
      // portal wrapper (Tailwind/HeadlessUI/MUI/Radix/AntD) stays detected!
      if (d === 0 && (st.pointerEvents === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse')) {
        return true;
      }
      const op = parseFloat(st.opacity);
      if (Number.isFinite(op)) {
        effOpacity *= op;
        if (op < 0.5 || effOpacity < 0.5) return true;
      }
    }
    const selfSt = styleOf(el);
    const selfHasBg = Boolean(selfSt.backgroundColor && selfSt.backgroundColor !== 'rgba(0, 0, 0, 0)' && selfSt.backgroundColor !== 'transparent');
    const selfHasShadow = Boolean(selfSt.boxShadow && selfSt.boxShadow !== 'none');
    if (!selfHasBg && !selfHasShadow && el.children?.length === 1) {
      const child = el.children[0];
      if (child && child.nodeType === 1) {
        if (child.getAttribute?.('aria-hidden') === 'true' || child.getAttribute?.('data-state') === 'closed' || child.inert || child.hidden) {
          return true;
        }
        const cst = styleOf(child);
        const cop = parseFloat(cst.opacity);
        if (cst.pointerEvents === 'none' || cst.display === 'none' || cst.visibility === 'hidden' || (Number.isFinite(cop) && cop < 0.5)) {
          return true;
        }
      }
    }
    return false;
  }

  function detectOverlay(allRoots, vis, vw, vh, floatingCandidates = [], semanticCandidates = null) {
    const candidates = [];
    const seen = new Set();

    const tryAdd = (el, semantic) => {
      if (!el || isIgnored(el) || seen.has(el) || el === document.body || el === document.documentElement) return;
      seen.add(el);
      const tag = upperTag(el);
      if (tag === 'HEADER' || tag === 'NAV' || tag === 'ASIDE' || tag === 'FOOTER' || tag === 'MAIN') return;
      const roleLow = (el.getAttribute('role') || '').toLowerCase();
      if (!semantic && (roleLow === 'complementary' || roleLow === 'region' || roleLow === 'status' || roleLow === 'banner' || roleLow === 'navigation')) return;
      if (isClosingOrNonBlockingOverlay(el, vis.styleOf)) return;
      const vr = vis.visibleRect(el, 'viewport');
      if (!vr) return;
      const [l, t, ri, b] = vr;
      const w = ri - l, h = b - t;
      if (w < 60 || h < 48) return;
      if (w * h > vw * vh * 0.92 && !semantic) return;
      const isCompactSize = w < 110 || h < 64 || (!semantic && (w <= 76 || h <= 76));
      const st = vis.styleOf(el);
      const pos = st.position;
      const zNum = effectiveZ(el, vis.styleOf);
      if (!semantic) {
        if (pos !== 'fixed' && pos !== 'absolute') return;
        // Skip fixed full-height sidebars and full-width top/bottom bars
        if ((h > vh * 0.82 && (l <= 2 || ri >= vw - 2)) || (w > vw * 0.85 && (t <= 2 || b >= vh - 2))) return;
        // Skip persistent corner-docked chat/support/cookie/assistant floating widgets
        const widgetHint = `${el.id || ''} ${el.getAttribute('aria-label') || ''} ${el.getAttribute('title') || ''} ${elementClassStr(el)}`;
        if (pos === 'fixed' && PERSISTENT_WIDGET_RE.test(widgetHint)) return;
        if (pos === 'fixed' && b >= vh - 36 && (ri >= vw - 36 || l <= 36) && w <= 380 && h <= 160) return;
        const hasSurface = hasVisualOverlaySurface(el, vis.styleOf, vis.rectOf, zNum);
        if (!hasSurface) return;
        const hasShadow = Boolean(st.boxShadow && st.boxShadow !== 'none');
        if (zNum < 5 && !hasShadow && !POPOVER_CLASS_RE.test(widgetHint) && el.parentElement !== document.body) return;
      }
      // Must actually be topmost at a probe point inside itself
      const probes = [[0.5, 0.5], [0.25, 0.25], [0.75, 0.25], [0.5, 0.75]];
      const onTop = probes.some(([u, v]) => {
        const hit = hitDeep(l + w * u, t + h * v);
        return hit && containsDeep(el, hit);
      });
      if (!onTop) return;

      const content = analyzeOverlayContent(el, vis, vr, roleLow);
      if (!content.hasAnyContent) return;
      if (isCompactSize && (!content.isInteractive || !content.isCompactDropdown)) return;
      if (!content.isInteractive && (w < 110 || h < 64)) return;
      if (!content.isInteractive && !(el.innerText || el.textContent || '').trim()) return;

      candidates.push({
        el,
        rect: [Math.round(l), Math.round(t), Math.round(w), Math.round(h)],
        z: zNum,
        semantic,
        area: w * h,
        tier: content.tier,
        isInteractive: content.isInteractive,
        interactiveCount: content.interactiveCount,
        isCompactSize,
      });
    };

    if (Array.isArray(semanticCandidates)) {
      for (const el of semanticCandidates) tryAdd(el, true);
    } else {
      for (const root of allRoots) {
        for (const el of root.querySelectorAll(OVERLAY_SELECTOR)) tryAdd(el, true);
      }
    }
    for (const el of floatingCandidates) tryAdd(el, false);

    if (!candidates.length) return null;

    // Keep tightest floating overlay root (drop outer full-screen wrappers containing a smaller panel
    // of equal or higher interactive tier so a passive nested tooltip never prunes an active dialog!)
    const pruned = candidates.filter(c => !candidates.some(o => o !== c && o.tier >= c.tier && containsDeep(c.el, o.el) && o.area < c.area * 0.85));
    // Also drop inner child sections that sit strictly inside a parent overlay panel of similar z & tier
    const roots = pruned.filter(c => !pruned.some(o => o !== c && o.tier >= c.tier && containsDeep(o.el, c.el) && o.z >= c.z));
    const list = roots.length ? roots : pruned;
    // Strict multi-overlay ranking:
    //   1) Active interactive overlays (dialogs/menus/popovers) ALWAYS outrank passive tooltips/banners
    //      regardless of pixel area or z-index;
    //   2) Higher effective z-index, then later DOM stacking order (most recently mounted on top);
    //   3) Richer interactive item count, semantic role, then area tie-breaker.
    list.sort((a, b) =>
      (b.tier - a.tier)
      || (b.z - a.z)
      || compareDomOrder(b.el, a.el)
      || (b.interactiveCount - a.interactiveCount)
      || (Number(b.semantic) - Number(a.semantic))
      || (b.area - a.area)
    );
    const top = list[0];
    if (!top) return null;

    const roleAttr = (top.el.getAttribute('role') || '').toLowerCase();
    const kind = (roleAttr === 'dialog' || roleAttr === 'alertdialog' || top.el.tagName === 'DIALOG' || top.el.getAttribute('aria-modal') === 'true')
      ? 'dialog'
      : (roleAttr === 'menu' || roleAttr === 'listbox'
        ? (top.isCompactSize ? 'popover' : 'menu')
        : (roleAttr === 'tooltip' || roleAttr === 'status' || !top.isInteractive ? 'tooltip' : 'popover'));

    let hasConfirm = false;
    for (const btn of top.el.querySelectorAll('button,input')) {
      if (!isExplicitSubmitControl(btn)) continue;
      if (btn.disabled || btn.getAttribute?.('aria-disabled') === 'true') continue;
      if (!vis.visibleRect(btn, 'viewport')) continue;
      hasConfirm = true;
      break;
    }

    const outsidePoint = findOutsidePoint(top.el, top.rect, vw, vh);
    const closePoint = findOverlayClosePoint(top.el, top.rect, vis, top.tier === 0 && top.interactiveCount === 0);
    return { el: top.el, kind, rect: top.rect, hasConfirm, outsidePoint, closePoint };
  }

  const DISMISS_INTERACTIVE_TAGS = new Set([
    'A', 'BUTTON', 'INPUT', 'SELECT', 'TEXTAREA', 'LABEL', 'SUMMARY', 'OPTION', 'DETAILS',
    'CANVAS', 'IMG', 'VIDEO', 'AUDIO', 'IFRAME', 'SVG', 'PATH',
  ]);
  const DISMISS_INTERACTIVE_ROLES = new Set([
    'button', 'link', 'tab', 'menuitem', 'menuitemcheckbox', 'menuitemradio', 'option',
    'checkbox', 'radio', 'switch', 'combobox', 'textbox', 'searchbox', 'slider',
    'spinbutton', 'treeitem', 'listbox', 'menubar',
  ]);
  const DISMISS_CHROME_ROLES = new Set(['navigation', 'banner', 'menubar', 'menu', 'tablist', 'toolbar']);
  const DISMISS_CHROME_STRICT_RE = /(?:^|[-_\s])(header|navbar|nav-bar|top-bar|topbar|sidebar|side-bar|side-nav|sidenav|menu-bar|menubar|app-bar|appbar)(?:$|[-_\s])/i;
  const DISMISS_CHROME_LOOSE_RE = /header|nav/i;

  function hasInteractiveHandler(el) {
    if (!el || el.nodeType !== 1) return false;
    if (el.hasAttribute?.('onclick') || el.hasAttribute?.('onmousedown') || el.hasAttribute?.('onpointerdown')) return true;
    if (typeof el.onclick === 'function' || typeof el.onmousedown === 'function' || typeof el.onpointerdown === 'function') return true;
    try {
      for (const k of Object.keys(el)) {
        if (k.startsWith('__reactProps$') || k.startsWith('__reactEventHandlers$')) {
          const props = el[k];
          if (props && (typeof props.onClick === 'function' || typeof props.onMouseDown === 'function' || typeof props.onPointerDown === 'function')) {
            return true;
          }
        }
      }
    } catch {}
    return false;
  }

  function isInChromeBar(el, vw, vh) {
    if (!el || el.nodeType !== 1 || el === document.body || el === document.documentElement) return false;
    const tag = upperTag(el);
    if (tag === 'HEADER' || tag === 'NAV' || tag === 'ASIDE') return true;
    const role = (el.getAttribute?.('role') || '').toLowerCase();
    if (DISMISS_CHROME_ROLES.has(role)) return true;
    const cls = `${elementClassStr(el)} ${el.id || ''}`.trim();
    if (cls && (DISMISS_CHROME_STRICT_RE.test(cls) || DISMISS_CHROME_LOOSE_RE.test(cls))) {
      const r = el.getBoundingClientRect?.();
      if (!r) return DISMISS_CHROME_STRICT_RE.test(cls);
      const isTopBar = r.top <= 48 && r.height > 0 && r.height <= 130;
      const isSideBar = r.left <= 48 && r.width > 0 && r.width <= 320 && r.height >= Math.min(200, vh * 0.35);
      const isCompactChrome = r.height > 0 && r.height <= 96 && r.width >= Math.min(200, vw * 0.2);
      if (isTopBar || isSideBar || isCompactChrome) return true;
    }
    return false;
  }

  function isInteractiveDismissBlocker(el) {
    if (!el || el.nodeType !== 1 || el === document.body || el === document.documentElement) return false;
    if (DISMISS_INTERACTIVE_TAGS.has(upperTag(el))) return true;
    const role = (el.getAttribute?.('role') || '').toLowerCase();
    if (DISMISS_INTERACTIVE_ROLES.has(role)) return true;
    const ce = el.getAttribute?.('contenteditable');
    if (el.isContentEditable || (ce !== null && ce !== undefined && ce.trim().toLowerCase() !== 'false')) return true;
    if (el.hasAttribute?.('tabindex')) {
      const ti = parseInt(el.getAttribute('tabindex'), 10);
      if (Number.isFinite(ti) && ti >= 0) return true;
    } else if (typeof el.tabIndex === 'number' && el.tabIndex >= 0) {
      return true;
    }
    if (hasInteractiveHandler(el)) return true;
    const st = getComputedStyle(el);
    if (st.cursor === 'pointer' || st.cursor === 'text') return true;
    return false;
  }

  function isNeutralBlankTarget(el, vw = innerWidth || 1, vh = innerHeight || 1) {
    if (!el || isIgnored(el)) return false;
    if (el === document.body || el === document.documentElement) {
      const st = getComputedStyle(el);
      return st.cursor !== 'pointer' && st.cursor !== 'text';
    }
    for (let n = el; n && n !== document.body && n !== document.documentElement; n = parentOf(n)) {
      if (isIgnored(n)) return false;
      if (isInteractiveDismissBlocker(n)) return false;
      if (isInChromeBar(n, vw, vh)) return false;
    }
    return true;
  }

  function elementsAtPointDeep(x, y) {
    const out = [];
    const seen = new Set();
    const pushEl = (el) => {
      if (!el || el.nodeType !== 1 || isIgnored(el) || seen.has(el)) return;
      seen.add(el);
      out.push(el);
    };
    const topDeep = hitDeep(x, y);
    if (topDeep) pushEl(topDeep);
    if (typeof document.elementsFromPoint === 'function') {
      try {
        for (const el of document.elementsFromPoint(x, y) || []) {
          if (!el || isIgnored(el)) continue;
          pushEl(el);
          let cur = el;
          while (cur?.shadowRoot && typeof cur.shadowRoot.elementFromPoint === 'function') {
            const next = cur.shadowRoot.elementFromPoint(x, y);
            if (!next || next === cur) break;
            pushEl(next);
            cur = next;
          }
        }
      } catch {}
    }
    return out;
  }

  function detectHeaderFloorY(vw, vh) {
    let floorY = 12;
    const headerSel = 'header,nav,[role=banner],[role=navigation],[role=menubar],[class*="header" i],[class*="nav" i]';
    try {
      const nodesList = document.querySelectorAll(headerSel);
      let checked = 0;
      for (const el of nodesList) {
        if (++checked > 80) break;
        if (isIgnored(el)) continue;
        const r = el.getBoundingClientRect?.();
        if (!r || r.height < 20 || r.height > 130 || r.top > 32 || r.bottom <= 0) continue;
        if (r.width < Math.min(200, vw * 0.25)) continue;
        const st = getComputedStyle(el);
        const hop = parseFloat(st.opacity);
        if (st.display === 'none' || st.visibility === 'hidden' || (Number.isFinite(hop) && hop < MIN_VISIBLE_OPACITY)) continue;
        floorY = Math.max(floorY, 76, Math.min(136, Math.round(r.bottom + 8)));
      }
    } catch {}
    return Math.min(floorY, Math.max(12, Math.round(vh * 0.35)));
  }

  function isSafeInertPoint(x, y, overlayEl, vw, vh) {
    const stack = elementsAtPointDeep(x, y);
    if (!stack.length) return { ok: false, hit: null, isBackdrop: false };
    if (overlayEl && stack.some(el => containsDeep(overlayEl, el))) {
      return { ok: false, hit: null, isBackdrop: false };
    }
    const hit = stack[0];
    if (overlayEl && hit !== document.body && hit !== document.documentElement) {
      const hst = getComputedStyle(hit);
      const hr = hit.getBoundingClientRect?.();
      const role = (hit.getAttribute?.('role') || '').toLowerCase();
      const isBackdrop = Boolean(
        hr && hst.position === 'fixed' && hr.width > vw * 0.7 && hr.height > vh * 0.7
        && !(hit.innerText || '').trim()
        && !DISMISS_INTERACTIVE_TAGS.has(upperTag(hit))
        && !DISMISS_INTERACTIVE_ROLES.has(role)
        && !hit.closest?.(BLANK_SURFACE_REJECT_SEL)
        && !isInChromeBar(hit, vw, vh),
      );
      if (isBackdrop) return { ok: true, hit, isBackdrop: true };
    }
    for (const el of stack) {
      if (el === document.body || el === document.documentElement) break;
      if (!isNeutralBlankTarget(el, vw, vh)) return { ok: false, hit: null, isBackdrop: false };
    }
    if (!isNeutralBlankTarget(hit, vw, vh)) return { ok: false, hit: null, isBackdrop: false };
    return { ok: true, hit, isBackdrop: false };
  }

  function findOutsidePoint(overlayEl, rect, vw = innerWidth || 1, vh = innerHeight || 1) {
    const [ol, ot, ow, oh] = rect || [0, 0, 0, 0];
    const or = ol + ow, ob = ot + oh;
    const minY = detectHeaderFloorY(vw, vh);
    const pad = 28;
    const pts = overlayEl ? [
      [ol - pad, Math.max(minY, ot + Math.min(40, oh * 0.25))],
      [ol - pad, Math.max(minY, ot + oh * 0.5)],
      [or + pad, Math.max(minY, ot + Math.min(40, oh * 0.25))],
      [or + pad, Math.max(minY, ot + oh * 0.5)],
      [ol + ow * 0.5, ob + pad],
      [ol + ow * 0.5, ot - pad],
      [ol - pad, ot - pad],
    ] : [];
    // Prefer neutral <main> whitespace and page margins well below top header chrome (bounded grid).
    const yStart = Math.max(minY, Math.min(76, Math.round(vh * 0.14)));
    for (let gy = 0; gy <= 4; gy++) {
      const y = yStart + ((vh - 16 - yStart) * gy) / 4;
      for (let gx = 0.08; gx <= 0.92; gx += 0.16) {
        pts.push([vw * gx, y]);
      }
    }
    if (minY < 76) {
      for (let gx = 0.12; gx <= 0.88; gx += 0.25) {
        pts.push([vw * gx, Math.max(minY, 24)]);
      }
    }

    let best = null;
    let probed = 0;
    for (const [rx, ry] of pts) {
      if (++probed > 36 && best) break;
      const x = Math.round(rx), y = Math.round(ry);
      if (x < 12 || y < minY || x > vw - 12 || y > vh - 12) continue;
      if (overlayEl && x >= ol - 8 && x <= or + 8 && y >= ot - 8 && y <= ob + 8) continue;

      const check = isSafeInertPoint(x, y, overlayEl, vw, vh);
      if (!check.ok || !check.hit) continue;
      if (check.isBackdrop) return [x, y];

      const safeMargin = [[14, 0], [-14, 0], [0, 14], [0, -14]].every(([dx, dy]) => {
        const nx = x + dx, ny = y + dy;
        if (nx < 6 || ny < minY || nx > vw - 6 || ny > vh - 6) return false;
        if (overlayEl && nx >= ol - 4 && nx <= or + 4 && ny >= ot - 4 && ny <= ob + 4) return false;
        return isSafeInertPoint(nx, ny, overlayEl, vw, vh).ok;
      });
      const inMain = Boolean(check.hit.closest?.('main,[role=main]'));
      const isNeutral = /^(BODY|HTML|MAIN|SECTION|ARTICLE|DIV)$/.test(upperTag(check.hit));
      const dist = overlayEl ? Math.hypot(x - (ol + ow * 0.5), y - (ot + oh * 0.5)) : Math.hypot(x - vw * 0.5, y - vh * 0.45);
      const score = (safeMargin ? 60 : 20)
        + (inMain ? 30 : 0)
        + (isNeutral ? 20 : 0)
        + (y >= 76 ? 10 : 0)
        - dist * 0.03;
      if (!best || score > best.score) best = { x, y, score };
      if (best.score >= 80) return [best.x, best.y];
    }
    return best ? [best.x, best.y] : null;
  }

  function scanFloatingCandidates(allRoots, vis, vw, vh) {
    const out = [];
    const seen = new Set();
    const filter = makeElementFilter(vis);
    const considerFloating = (el) => {
      if (!el || seen.has(el)) return false;
      seen.add(el);
      const tag = upperTag(el);
      if (tag === 'SPAN' || tag === 'A' || tag === 'P' || tag === 'IMG' || tag === 'INPUT' || tag === 'BUTTON' || tag === 'SVG') return false;
      const r = el.getBoundingClientRect();
      if (r.width < 60 || r.height < 48 || r.bottom <= 0 || r.top >= vh || r.right <= 0 || r.left >= vw) return false;
      const st = vis.styleOf(el);
      if (st.position === 'fixed' || st.position === 'absolute') {
        out.push(el);
      }
      return true;
    };
    // Scan body-appended portal roots from the end backwards FIRST so huge >2400-node tables inside
    // #root NEVER starve React/AntD/Radix/Vue portals mounted at the tail of document.body!
    if (document.body?.children?.length) {
      let portalScanned = 0;
      const kids = document.body.children;
      for (let i = kids.length - 1; i >= 0 && portalScanned < 600; i--) {
        const child = kids[i];
        if (!child || isIgnored(child) || PRUNE_TAGS.has(upperTag(child))) continue;
        // Skip the primary app mount container in this fast tail pass (main TreeWalker covers it).
        if (i === 0 && kids.length > 1 && child.childElementCount > 4) continue;
        const cst = vis.styleOf(child);
        if (cst.display === 'none' || cst.visibility === 'hidden') continue;
        if (considerFloating(child)) portalScanned++;
        const pw = document.createTreeWalker(child, NodeFilter.SHOW_ELEMENT, filter);
        for (let pel; (pel = pw.nextNode()) && portalScanned < 600;) {
          if (considerFloating(pel)) portalScanned++;
        }
      }
    }
    for (const root of allRoots) {
      let scanned = 0;
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, filter);
      for (let el; (el = walker.nextNode()) && scanned < 2400;) {
        if (considerFloating(el)) scanned++;
      }
    }
    return out;
  }

  function overlayState() {
    const vw = innerWidth || 1, vh = innerHeight || 1;
    const allRoots = collectRoots();
    const vis = createVisHelper(vw, vh);
    const floating = scanFloatingCandidates(allRoots, vis, vw, vh);
    const ov = detectOverlay(allRoots, vis, vw, vh, floating);
    if (!ov) {
      return { open: false };
    }
    const out = { open: true, kind: ov.kind, rect: ov.rect, hasConfirm: ov.hasConfirm, outsidePoint: ov.outsidePoint };
    if (Array.isArray(ov.closePoint) && ov.closePoint.length === 2) {
      out.closePoint = ov.closePoint;
    }
    return out;
  }

  const NON_CONFIRM_POPOVER_KINDS = new Set(['popover', 'menu', 'listbox']);
  const BLANK_SURFACE_REJECT_SEL = 'a[href],button,input,select,textarea,label,[role=button],[role=link],[role=tab],[role=menuitem],[role=option],[role=checkbox],[role=radio],[role=combobox],[role=switch],[contenteditable]:not([contenteditable="false"]),[tabindex]:not([tabindex="-1"])';
  const BTN_QUERY_SEL = 'button,[role=button],input[type=button],input[type=submit]';
  const isBtnTagOrRole = el => {
    const t = upperTag(el);
    return t === 'BUTTON' || (el.getAttribute?.('role') || '').trim().toLowerCase() === 'button'
      || (t === 'INPUT' && ['button', 'submit'].includes((el.type || '').toLowerCase()));
  };
  const isNativeDisabled = el => Boolean(el?.disabled || el?.matches?.(':disabled'));
  const isAriaDisabled = el => Boolean(el?.getAttribute?.('aria-disabled') === 'true' || el?.closest?.('[aria-disabled="true"]'));
  const isElementDisabled = el => isNativeDisabled(el) || isAriaDisabled(el);
  const visibleBox = el => {
    if (!el?.isConnected || el.inert) return null;
    const st = getComputedStyle(el), r = el.getBoundingClientRect();
    return (st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse' || r.width <= 0 || r.height <= 0) ? null : r;
  };
  let lastObservedNonConfirmOverlay = false;

  function isVerifiedBlankSurfacePoint(x, y, overlayEl, vw = innerWidth || 1, vh = innerHeight || 1) {
    if (!Number.isFinite(x) || !Number.isFinite(y)) return false;
    const rx = Math.round(x), ry = Math.round(y);
    if (rx < 6 || ry < 6 || rx > vw - 6 || ry > vh - 6) return false;
    const rawHit = document.elementFromPoint(rx, ry);
    const hit = hitDeep(rx, ry) || rawHit;
    if (!hit || isIgnored(hit)) return false;
    if (overlayEl && (containsDeep(overlayEl, hit) || (rawHit && containsDeep(overlayEl, rawHit)))) return false;
    for (const node of (rawHit && rawHit !== hit ? [hit, rawHit] : [hit])) {
      for (let n = node; n && n !== document.body && n !== document.documentElement; n = parentOf(n)) {
        if (isIgnored(n) || n.isContentEditable || n.matches?.(BLANK_SURFACE_REJECT_SEL) || getComputedStyle(n).cursor === 'pointer') return false;
      }
    }
    return getComputedStyle(hit).cursor !== 'pointer' && isSafeInertPoint(rx, ry, overlayEl, vw, vh).ok;
  }

  function findVerifiedBlankOutsidePoint(ov, vw, vh) {
    const [ol, ot, ow, oh] = ov.rect || [0, 0, 0, 0];
    const or = ol + ow, ob = ot + oh, minY = detectHeaderFloorY(vw, vh);
    const midY = Math.max(minY, ot + oh * 0.5), topY = Math.max(minY, ot + Math.min(40, oh * 0.25));
    const cands = [
      ...(Array.isArray(ov.outsidePoint) && ov.outsidePoint.length === 2 ? [ov.outsidePoint] : []),
      [ol - 28, midY], [or + 28, midY], [ol - 64, midY], [or + 64, midY],
      [ol - 28, topY], [or + 28, topY], [ol + ow * 0.5, ob + 28], [ol + ow * 0.5, ob + 64],
      [vw * 0.08, Math.max(minY, vh * 0.5)], [vw * 0.92, Math.max(minY, vh * 0.5)], [vw * 0.5, vh - 24],
    ];
    for (const [rx, ry] of cands) {
      const x = Math.round(rx), y = Math.round(ry);
      if (x < 6 || y < minY || x > vw - 6 || y > vh - 6) continue;
      if (x >= ol - 8 && x <= or + 8 && y >= ot - 8 && y <= ob + 8) continue;
      if (isVerifiedBlankSurfacePoint(x, y, ov.el, vw, vh)) return [x, y];
    }
    return null;
  }

  function isPlainButtonEl(el) {
    if (!el || el.nodeType !== 1 || isIgnored(el) || !isBtnTagOrRole(el)) return false;
    if ((el.getAttribute?.('aria-expanded') || '').trim().toLowerCase() === 'true') return false;
    const hasPopup = n => { const v = (n?.getAttribute?.('aria-haspopup') || '').trim().toLowerCase(); return Boolean(v && v !== 'false'); };
    for (let n = el, d = 0; n && n !== document.body && n !== document.documentElement && d < 3; n = parentOf(n), d++) {
      if (hasPopup(n)) return false;
    }
    return !hasPopup(el.querySelector?.('[aria-haspopup]'));
  }

  function controlsOverlay(el, overlayEl) {
    const root = el?.getRootNode?.() || document;
    for (let n = el, d = 0; n && n !== document.body && n !== document.documentElement && d < 2; n = parentOf(n), d++) {
      for (const cid of (n.getAttribute?.('aria-controls') || '').trim().split(/\s+/)) {
        const ctrl = cid && (root.getElementById?.(cid) || document.getElementById?.(cid));
        if (ctrl?.isConnected && (ctrl === overlayEl || containsDeep(overlayEl, ctrl) || containsDeep(ctrl, overlayEl))) return true;
      }
    }
    return false;
  }

  function detectLiveNonConfirmOverlay() {
    const vw = innerWidth || 1, vh = innerHeight || 1, allRoots = collectRoots(), vis = createVisHelper(vw, vh);
    const ov = detectOverlay(allRoots, vis, vw, vh, scanFloatingCandidates(allRoots, vis, vw, vh));
    return (ov?.el && !ov.hasConfirm && NON_CONFIRM_POPOVER_KINDS.has(ov.kind)) ? { ov, vw, vh } : null;
  }

  function findPreDismissButton(spec) {
    if (spec?.id !== undefined && spec?.id !== null) {
      const el = getEntryElement(spec.id);
      return isPlainButtonEl(el) ? el : null;
    }
    if (Number.isFinite(spec?.x) && Number.isFinite(spec?.y)) {
      for (let n = hitDeep(spec.x, spec.y), d = 0; n && n !== document.body && n !== document.documentElement && d < 6; n = parentOf(n), d++) {
        if (isIgnored(n)) return null;
        if (isBtnTagOrRole(n)) return isPlainButtonEl(n) ? n : null;
      }
      return null;
    }
    const t = spec?.target;
    if (!t || typeof t !== 'object') return null;
    const wr = String(t.role || '').trim().toLowerCase();
    if (wr && wr !== 'button' && wr !== 'submit') return null;
    const wn = normAccName(t.name);
    const sel = (typeof t.selector === 'string' && t.selector.trim()) ? t.selector.trim() : BTN_QUERY_SEL;
    for (const root of collectRoots()) {
      let list = [];
      try { list = root.querySelectorAll(sel); } catch { return null; }
      for (const el of list) {
        if (!isPlainButtonEl(el)) continue;
        const r = visibleBox(el);
        if (!r) continue;
        if (wn) { const nm = normAccName(elementName(el, r)); if (t.exact ? nm !== wn : !nm.includes(wn)) continue; }
        return el;
      }
    }
    return null;
  }

  function inspectPreDismiss(spec = {}) {
    if (!isTop || !lastObservedNonConfirmOverlay) return { needed: false, overlayOpen: false };
    const btn = findPreDismissButton(spec), r = visibleBox(btn);
    if (!r) return { needed: false, overlayOpen: true };
    const live = detectLiveNonConfirmOverlay();
    if (!live) { lastObservedNonConfirmOverlay = false; return { needed: false, overlayOpen: false }; }
    const { ov, vw, vh } = live;
    if (containsDeep(ov.el, btn) || controlsOverlay(btn, ov.el)) return { needed: false, overlayOpen: true };
    const outsidePoint = findVerifiedBlankOutsidePoint(ov, vw, vh);
    if (!outsidePoint) return { needed: false, overlayOpen: true };
    return {
      needed: true, overlayOpen: true, outsidePoint, overlayKind: ov.kind, overlayRect: ov.rect,
      target: {
        id: (spec.id !== undefined && spec.id !== null) ? Number(spec.id) : null,
        name: elementName(btn, r), attrKey: elementAttrKey(btn),
        cx: r.left + r.width * 0.5, cy: r.top + r.height * 0.5, disabled: isElementDisabled(btn),
      },
    };
  }

  function relocateOuterButton(prev) {
    if (!prev || typeof prev !== 'object') return null;
    const numId = (prev.id !== undefined && prev.id !== null && Number.isFinite(Number(prev.id))) ? Number(prev.id) : null;
    if (numId !== null) {
      const cur = nodes.get(numId)?.ref?.deref(), r = visibleBox(cur);
      if (r) {
        checkRow(cur, nodes.get(numId));
        return { el: cur, r, dist: Math.hypot((r.left + r.width * 0.5) - prev.cx, (r.top + r.height * 0.5) - prev.cy), remounted: false };
      }
    }
    const wantName = normAccName(prev.name), wantAttr = String(prev.attrKey || ''), maxDist = (wantName || wantAttr) ? 64 : 16;
    let best = null;
    for (const root of collectRoots()) {
      for (const cand of root.querySelectorAll(BTN_QUERY_SEL)) {
        if (!isPlainButtonEl(cand)) continue;
        const r = visibleBox(cand);
        if (!r) continue;
        const dist = Math.hypot((r.left + r.width * 0.5) - prev.cx, (r.top + r.height * 0.5) - prev.cy);
        if (dist > maxDist) continue;
        if ((wantAttr || wantName) && !(wantAttr && elementAttrKey(cand) === wantAttr) && !(wantName && normAccName(elementName(cand, r)) === wantName)) continue;
        if (!best || dist < best.dist) best = { el: cand, r, dist, remounted: numId !== null };
      }
    }
    if (best && numId !== null) {
      const { el, r } = best, inRow = isInDataRow(el);
      checkRow(el, nodes.get(numId) || elementMetaById.get(numId));
      const meta = {
        rowIdentity: rowEvidence(el)?.identity,
        tag: el.tagName, role: computedRole(el), name: elementName(el, r), attrKey: elementAttrKey(el),
        rect: [Math.round(r.left), Math.round(r.top), Math.round(r.width), Math.round(r.height)],
        cx: Math.round(r.left + r.width * 0.5), cy: Math.round(r.top + r.height * 0.5), inRow, inDataRow: inRow,
      };
      nodes.set(numId, { ref: new WeakRef(el), ...meta }); elToId.set(el, numId); recordElementMeta(numId, meta);
    }
    return best;
  }

  async function waitPreDismissSettle(prevTarget, prevOvKind, prevOvRect, initialWaitMs = 40, mode = 'overlay') {
    const rawInit = (initialWaitMs === undefined || initialWaitMs === null) ? 40 : Number(initialWaitMs);
    const initMs = Number.isFinite(rawInit) ? clamp(Math.round(rawInit), 0, 80) : 40;
    const isOvClosed = (live) => {
      if (!live || (prevOvKind && live.ov.kind !== prevOvKind)) return true;
      if (Array.isArray(prevOvRect) && prevOvRect.length === 4 && Array.isArray(live.ov.rect) && live.ov.rect.length === 4) {
        const [ax, ay, aw, ah] = prevOvRect, [bx, by, bw, bh] = live.ov.rect;
        return Math.abs(bw - aw) > Math.max(48, aw * 0.35) || Math.abs(bh - ah) > Math.max(48, ah * 0.35)
          || Math.hypot((bx + bw * 0.5) - (ax + aw * 0.5), (by + bh * 0.5) - (ay + ah * 0.5)) > Math.max(80, Math.min(aw, ah) * 0.6);
      }
      return false;
    };
    let closed = false, found = null;
    for (const w of [initMs, 60]) {
      if (w > 0) await pause(w);
      closed = mode === 'blur' ? true : isOvClosed(detectLiveNonConfirmOverlay());
      found = relocateOuterButton(prevTarget);
      if (closed && found && !isElementDisabled(found.el)) break;
    }
    if (closed && mode !== 'blur') lastObservedNonConfirmOverlay = false;
    if (!found) return { closed, found: false, disabled: false, shifted: false, remounted: false };
    return {
      closed, found: true, disabled: isElementDisabled(found.el),
      x: found.r.left + found.r.width * 0.5, y: found.r.top + found.r.height * 0.5,
      shifted: found.dist > 1.5 && found.dist <= 64, remounted: found.remounted,
    };
  }

  // -------------------- SPA Primary & Coordinate-Aware Scroll Container Detection --------------------
  let primaryScrollerRef = null;
  let lastScrollTargetRef = null;

  function isScrollableOnAxis(el, axis = 'y') {
    if (!el || el.nodeType !== 1 || el === document.documentElement || el === document.body) return false;
    const st = getComputedStyle(el);
    if (axis === 'x') {
      return el.scrollWidth > el.clientWidth + 4 && /auto|scroll|overlay/.test(st.overflowX);
    }
    return el.scrollHeight > el.clientHeight + 4 && /auto|scroll|overlay/.test(st.overflowY);
  }

  function findScrollableAt(x, y, axis = 'y') {
    let el = hitDeep(x, y);
    for (; el && el !== document.documentElement && el !== document.body; el = parentOf(el)) {
      if (isScrollableOnAxis(el, axis)) return el;
    }
    return null;
  }

  function findPrimaryScroller(scrollables, vw, vh) {
    const se = document.scrollingElement || document.documentElement;
    if (se && se.scrollHeight > (se.clientHeight || vh) + 32) {
      return { el: se, rect: [0, 0, vw, vh], isDocument: true };
    }
    const minW = Math.min(240, vw * 0.18);
    const minH = Math.min(160, vh * 0.18);
    let best = null;
    for (const { el, rect } of scrollables) {
      const [l, t, ri, b] = rect;
      const w = ri - l, h = b - t;
      const maxY = el.scrollHeight - el.clientHeight;
      if (maxY <= 32) continue;
      if (w < minW || h < minH) continue;
      const score = w * h + (el.tagName === 'MAIN' ? vw * vh * 0.5 : 0);
      if (!best || score > best.score) best = { el, rect, isDocument: false, score };
    }
    if (best) return best;
    return { el: se, rect: [0, 0, vw, vh], isDocument: true };
  }

  function findModalScroller(allRoots, vis, vw, vh, axis = 'y') {
    const floating = scanFloatingCandidates(allRoots, vis, vw, vh);
    const ov = detectOverlay(allRoots, vis, vw, vh, floating);
    if (!ov?.el) return null;
    let best = null;
    if (isScrollableOnAxis(ov.el, axis)) {
      const vr = vis.visibleRect(ov.el, 'viewport');
      if (vr) best = { el: ov.el, area: (vr[2] - vr[0]) * (vr[3] - vr[1]) };
    }
    const walker = document.createTreeWalker(ov.el, NodeFilter.SHOW_ELEMENT, makeElementFilter(vis));
    let n, budget = 0;
    while ((n = walker.nextNode()) && ++budget < 600) {
      if (!isScrollableOnAxis(n, axis)) continue;
      const vr = vis.visibleRect(n, 'viewport');
      if (!vr) continue;
      const area = (vr[2] - vr[0]) * (vr[3] - vr[1]);
      if (!best || area > best.area) best = { el: n, area };
    }
    return best?.el || null;
  }

  function scrollTarget(id, atX = null, atY = null, axis = 'y') {
    const vw = innerWidth || 1, vh = innerHeight || 1;
    let el = null;
    if (id !== undefined && id !== null) {
      el = nodes.get(Number(id))?.ref?.deref() || null;
      if (el && el.isConnected && !isScrollableOnAxis(el, axis)) {
        for (let p = parentOf(el); p && p !== document.documentElement && p !== document.body; p = parentOf(p)) {
          if (isScrollableOnAxis(p, axis)) { el = p; break; }
        }
      }
    } else if (Number.isFinite(atX) && Number.isFinite(atY)) {
      el = findScrollableAt(atX, atY, axis);
      lastScrollTargetRef = el ? new WeakRef(el) : null;
      if (!el) {
        const se = document.scrollingElement || document.documentElement;
        return {
          x: Math.round(atX), y: Math.round(atY),
          top: Math.round(scrollY), left: Math.round(scrollX),
          maxY: Math.max(0, Math.round((se?.scrollHeight || vh) - vh)),
          maxX: Math.max(0, Math.round((se?.scrollWidth || vw) - vw)),
        };
      }
      return {
        x: Math.round(atX), y: Math.round(atY),
        top: Math.round(el.scrollTop), left: Math.round(el.scrollLeft),
        maxY: Math.max(0, Math.round(el.scrollHeight - el.clientHeight)),
        maxX: Math.max(0, Math.round(el.scrollWidth - el.clientWidth)),
      };
    } else {
      // Modal-first scroll: if an active dialog/popover/listbox is open and scrollable, scroll it before background!
      const allRoots = collectRoots();
      const vis = createVisHelper(vw, vh);
      el = findModalScroller(allRoots, vis, vw, vh, axis)
        || (axis === 'x' ? null : (primaryScrollerRef?.deref() || null));
    }
    if (!el || !el.isConnected) {
      const allRoots = collectRoots();
      const vis = createVisHelper(vw, vh);
      const filter = makeElementFilter(vis);
      const scrollables = [];
      for (const root of allRoots) {
        const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, filter);
        let n, budget = 0;
        while ((n = walker.nextNode()) && ++budget < 1800) {
          if (n === document.scrollingElement) continue;
          const vr = vis.visibleRect(n, 'viewport');
          if (!vr) continue;
          const st = vis.styleOf(n);
          const matchAxis = axis === 'x'
            ? (n.scrollWidth > n.clientWidth + 32 && /auto|scroll|overlay/.test(st.overflowX))
            : (n.scrollHeight > n.clientHeight + 32 && /auto|scroll|overlay/.test(st.overflowY));
          if (matchAxis) scrollables.push({ el: n, rect: vr });
        }
      }
      if (axis === 'x' && scrollables.length) {
        scrollables.sort((a, b) => ((b.rect[2] - b.rect[0]) * (b.rect[3] - b.rect[1])) - ((a.rect[2] - a.rect[0]) * (a.rect[3] - a.rect[1])));
        el = scrollables[0].el;
      } else {
        el = findPrimaryScroller(scrollables, vw, vh).el;
      }
    }
    lastScrollTargetRef = el ? new WeakRef(el) : null;
    if (!el || el === document.scrollingElement || el === document.documentElement || el === document.body) {
      const se = document.scrollingElement || document.documentElement;
      return {
        x: Math.round(vw * 0.5), y: Math.round(vh * 0.5),
        rect: [0, 0, Math.round(vw), Math.round(vh)],
        top: Math.round(scrollY), left: Math.round(scrollX),
        maxY: Math.max(0, Math.round((se?.scrollHeight || vh) - vh)),
        maxX: Math.max(0, Math.round((se?.scrollWidth || vw) - vw)),
      };
    }
    const r = el.getBoundingClientRect();
    const l = clamp(r.left, 0, vw), t = clamp(r.top, 0, vh);
    const ri = clamp(r.right, 0, vw), b = clamp(r.bottom, 0, vh);
    // Prefer a point inside the scroller that isn't directly on a <canvas> (which may intercept wheel events)
    let px = Math.round((l + ri) * 0.5), py = Math.round((t + b) * 0.5);
    for (const [u, v] of [[0.5, 0.25], [0.85, 0.5], [0.15, 0.5], [0.5, 0.85], [0.5, 0.5]]) {
      const tx = Math.round(l + (ri - l) * u), ty = Math.round(t + (b - t) * v);
      const hit = hitDeep(tx, ty);
      if (hit && containsDeep(el, hit) && hit.tagName !== 'CANVAS') { px = tx; py = ty; break; }
    }
    return {
      x: px, y: py,
      rect: [Math.round(l), Math.round(t), Math.round(ri), Math.round(b)],
      top: Math.round(el.scrollTop), left: Math.round(el.scrollLeft),
      maxY: Math.max(0, Math.round(el.scrollHeight - el.clientHeight)),
      maxX: Math.max(0, Math.round(el.scrollWidth - el.clientWidth)),
    };
  }

  function verifyOrFallbackScroll(id, dx, dy, beforeTop, beforeLeft, useLastTarget = false) {
    const el = useLastTarget
      ? (lastScrollTargetRef?.deref() || null)
      : (id !== undefined && id !== null ? nodes.get(Number(id))?.ref?.deref() : primaryScrollerRef?.deref());
    const isDoc = !el || !el.isConnected || el === document.scrollingElement || el === document.documentElement || el === document.body;
    const readPos = () => isDoc
      ? [Math.round(scrollY), Math.round(scrollX), Math.max(0, Math.round((document.scrollingElement?.scrollHeight || innerHeight) - innerHeight)), Math.max(0, Math.round((document.scrollingElement?.scrollWidth || innerWidth) - innerWidth))]
      : [Math.round(el.scrollTop), Math.round(el.scrollLeft), Math.max(0, Math.round(el.scrollHeight - el.clientHeight)), Math.max(0, Math.round(el.scrollWidth - el.clientWidth))];
    let [curTop, curLeft, maxY, maxX] = readPos();
    // If wheel event was swallowed by a chart/canvas/nested layer, scroll ONLY the targeted container!
    if (curTop === beforeTop && curLeft === beforeLeft && (dy !== 0 || dx !== 0)) {
      if (isDoc) window.scrollBy({ top: dy, left: dx, behavior: 'instant' });
      else el.scrollBy({ top: dy, left: dx, behavior: 'instant' });
      [curTop, curLeft, maxY, maxX] = readPos();
    }
    return { beforeTop, afterTop: curTop, beforeLeft, afterLeft: curLeft, maxY, maxX };
  }

  // -------------------- Read-only AuthGate / PDF / VirtualGrid / SPA Loading Detectors --------------------
  function detectAuthGate(allRoots, vis, pre = null) {
    const CAPTCHA_HOST_RE = /challenges\.cloudflare\.com|turnstile|recaptcha|hcaptcha|geetest|arkoselabs|funcaptcha|captcha/i;
    const CAPTCHA_TXT_RE = /verify you are human|i'?m not a robot|人机验证|安全验证|拖动滑块|完成验证|请点击图中/i;
    const MFA_TXT_RE = /two-factor|2fa|authenticator|verification code|one-time code|扫码登录|微信扫码|短信验证码|双重验证|二次验证/i;
    const frames = pre?.frames || allRoots.flatMap(r => Array.from(r.querySelectorAll('iframe')));
    for (const fr of frames) {
      const src = `${fr.getAttribute('src') || ''} ${fr.getAttribute('title') || ''}`;
      if (CAPTCHA_HOST_RE.test(src) && vis.visibleRect(fr, 'viewport')) {
        return { kind: 'captcha', reason: `检测到人机校验组件 (${compact(src, 80)})` };
      }
    }
    const capEls = pre?.captchaEls || allRoots.flatMap(r => Array.from(r.querySelectorAll('[class*="captcha" i],[id*="captcha" i],[class*="turnstile" i],[data-sitekey]')));
    for (const el of capEls) {
      if (vis.visibleRect(el, 'viewport')) {
        return { kind: 'captcha', reason: '页面存在可见人机验证/验证码组件，需人工完成验证' };
      }
    }
    const bodyText = compact((document.body?.innerText || '').slice(0, 1500), 600);
    if (CAPTCHA_TXT_RE.test(bodyText)) {
      return { kind: 'captcha', reason: '页面提示需完成人机安全验证，请交由用户处理' };
    }
    const hasOtpInput = pre ? pre.hasOtpInput : Boolean(document.querySelector('input[autocomplete="one-time-code"],input[name*="otp" i],input[name*="totp" i],input[name*="mfa" i]'));
    if (hasOtpInput || (MFA_TXT_RE.test(bodyText) && !document.querySelector('article,table,[role=grid]'))) {
      return { kind: 'mfa', reason: '页面需要扫码/短信/二次验证（MFA），建议交由用户完成' };
    }
    const pathLow = (location.pathname + location.search).toLowerCase();
    const pwdEls = pre?.pwdEls || Array.from(document.querySelectorAll('input[type="password"]'));
    const hasPwd = pwdEls.some(el => vis.visibleRect(el, 'viewport'));
    if (hasPwd && /(login|signin|sign-in|sso|oauth|auth|passport|account)/i.test(pathLow)) {
      return { kind: 'login', reason: '页面已跳转至登录页（检测到密码输入框），如需复用真实 Chrome 登录态请切换或人工登录' };
    }
    return null;
  }

  function detectLoadingHint(allRoots, vis, preLoadingEls = null) {
    let busyCount = 0;
    let spinnerCount = 0;
    const list = preLoadingEls || allRoots.flatMap(r => Array.from(r.querySelectorAll('[aria-busy="true"],.ant-spin-spinning,.el-loading-mask:not([style*="display: none"]),[class*="skeleton" i],[class*="loading-spinner" i]')));
    for (const el of list) {
      if (vis.visibleRect(el, 'viewport')) {
        if (el.getAttribute('aria-busy') === 'true') busyCount++;
        else spinnerCount++;
      }
    }
    const mainTxt = compact((document.querySelector('main,[role=main]')?.innerText || document.body?.innerText || '').slice(0, 200), 120);
    const loadingText = /^(loading|加载中|正在加载|请稍候)[\s.。…]*$/i.test(mainTxt);
    if (!busyCount && !spinnerCount && !loadingText) return null;
    return { busyCount, spinnerCount, loadingText };
  }

  function detectPdfInfo() {
    if (document.contentType === 'application/pdf') {
      return { isPdf: true, url: location.href, hint: '当前页面是内置 PDF 视图，页面 DOM 控件为空；可下载后用文本解析或截图阅读' };
    }
    const embed = document.querySelector('embed[type="application/pdf"],object[type="application/pdf"]');
    if (embed) {
      const r = embed.getBoundingClientRect();
      if (r.width >= 300 && r.height >= 200) {
        return { isPdf: true, url: embed.getAttribute('src') || embed.getAttribute('data') || location.href, hint: '检测到嵌入式 PDF 查看器' };
      }
    }
    return null;
  }

  function detectVirtualGrid(allRoots, vis, preGrids = null, scrollables = []) {
    const grids = preGrids || allRoots.flatMap(r => Array.from(r.querySelectorAll('[role=grid],[role=treegrid],.ag-root,.ag-body-viewport,[data-tanstack-table]')));
    for (const g of grids) {
      const vr = vis.visibleRect(g, 'viewport');
      if (!vr) continue;
      const totalRows = Number(g.getAttribute('aria-rowcount')) || null;
      const rowsVisible = g.querySelectorAll('[role=row],.ag-row,tr').length;
      const xScrollable = g.scrollWidth > g.clientWidth + 24
        || Array.from(g.querySelectorAll('.ag-body-horizontal-scroll-viewport,[style*="overflow"]')).some(c => c.scrollWidth > c.clientWidth + 24);
      if (totalRows && totalRows > rowsVisible + 5) {
        return { rowsVisible, totalRows, xScrollable, hint: '检测到虚拟滚动表格：可用 op="collect_list" 自动边滚边去重采集全量行，横向可用 op="scroll" axis="x"' };
      }
      if (xScrollable && rowsVisible >= 3) {
        return { rowsVisible, totalRows, xScrollable, hint: '检测到可横向滚动的数据表格，可用 op="scroll" axis="x" dx=400 查看右侧列' };
      }
    }
    for (const { el } of scrollables) {
      if (el.scrollHeight > el.clientHeight * 3 && el.scrollHeight >= 1500) {
        const rowsVisible = el.querySelectorAll('[role=row],[role=listitem],.ag-row,[data-index],[data-row-id],[class*="row" i]').length;
        if (rowsVisible >= 4 && rowsVisible <= 60) {
          return {
            rowsVisible,
            totalRows: null,
            xScrollable: el.scrollWidth > el.clientWidth + 24,
            hint: '检测到虚拟滚动列表/表格：可用 op="collect_list" 自动边滚边去重采集全量行',
          };
        }
      }
    }
    return null;
  }

  function observe(opts = {}) {
    if (opts.showCursor && isTop) {
      showCursor(opts.cursorX, opts.cursorY);
    } else {
      keepAlive();
    }
    const started = performance.now();
    const scope = opts.scope === 'all' ? 'all' : 'viewport';
    const query = String(opts.query || '').trim().toLowerCase();
    const maxItems = clamp(Number(opts.maxItems) || 100, 1, 300);
    const maxText = clamp(Number(opts.maxTextChars ?? 3000), 0, 20000);
    const vw = innerWidth || 1, vh = innerHeight || 1;
    const idOffset = Math.max(0, Number(opts.idOffset) || 0);

    pruneDisconnectedNodes();
    const vis = createVisHelper(vw, vh);
    const rootMeta = {
      hasCustomElements: false,
      hasOpaqueContainers: false,
      strongOpaqueCount: 0,
      styledOpaqueCount: 0,
      sparseOpaqueCount: 0,
    };
    const allRoots = collectRoots(rootMeta, vis);
    const regions = new Map();

    const seen = new Set();
    const raw = [];
    const floatingCandidates = [];
    const semanticOverlays = [];
    const scrollables = [];
    const preAuth = { frames: [], captchaEls: [], pwdEls: [], hasOtpInput: false };
    const preLoading = [];
    const preGrids = [];
    let hasIframes = false;

    const inspectWalkNode = (el) => {
      const tag = upperTag(el);
      if (isTop) {
        if (tag === 'IFRAME') preAuth.frames.push(el);
        else if (tag === 'INPUT') {
          const t = (el.type || '').toLowerCase();
          if (t === 'password') preAuth.pwdEls.push(el);
          const ac = (el.getAttribute('autocomplete') || '').toLowerCase();
          const nm = (el.getAttribute('name') || '').toLowerCase();
          if (ac === 'one-time-code' || /otp|totp|mfa/.test(nm)) preAuth.hasOtpInput = true;
        }
        const clsId = `${elementClassStr(el)} ${el.id || ''}`;
        if (/captcha|turnstile/i.test(clsId) || el.hasAttribute('data-sitekey')) preAuth.captchaEls.push(el);
        if (el.getAttribute('aria-busy') === 'true' || /ant-spin-spinning|el-loading-mask|skeleton|loading-spinner/i.test(clsId)) {
          preLoading.push(el);
        }
        const roleLow = (el.getAttribute('role') || '').toLowerCase();
        if (roleLow === 'grid' || roleLow === 'treegrid' || /ag-root|ag-body-viewport/.test(clsId) || el.hasAttribute('data-tanstack-table')) {
          preGrids.push(el);
        }
      }
      if (el.matches?.(OVERLAY_SELECTOR)) semanticOverlays.push(el);

      const vr = vis.visibleRect(el, 'viewport');
      if (!vr) return false;
      const rw = vr[2] - vr[0], rh = vr[3] - vr[1];
      if (rw < 6 || rh < 6) return false;
      const st = vis.styleOf(el);

      if ((st.position === 'fixed' || st.position === 'absolute') && rw >= 60 && rh >= 48
          && tag !== 'SPAN' && tag !== 'A' && tag !== 'P' && tag !== 'IMG' && tag !== 'SVG' && tag !== 'INPUT' && tag !== 'BUTTON') {
        floatingCandidates.push(el);
      }

      const isScroll = el !== document.scrollingElement
        && ((el.scrollHeight > el.clientHeight + 8 && /auto|scroll|overlay/.test(st.overflowY))
          || (el.scrollWidth > el.clientWidth + 8 && /auto|scroll|overlay/.test(st.overflowX)));
      if (isScroll) scrollables.push({ el, rect: vr });

      if (seen.has(el)) return true;
      if (tag === 'LABEL') {
        const ctrl = el.control || el.querySelector('input[type=checkbox],input[type=radio]');
        if (ctrl && seen.has(ctrl)) return true;
      }
      const clsStr = elementClassStr(el);
      const isSmallIcon = isSmallIconCandidate(el, tag, rw, rh, clsStr);
      const isPtr = st.cursor === 'pointer' && rw * rh < vw * vh * 0.25
        && !el.querySelector(INTERACTIVE_ANCESTOR)
        && !el.closest(INTERACTIVE_ANCESTOR);
      if (isScroll || (isPtr && (el.childElementCount <= 6 || tag === 'LI' || tag === 'A' || isSmallIcon))) {
        const up = parentOf(el);
        if (isPtr && !isScroll && up && up.nodeType === 1 && vis.styleOf(up).cursor === 'pointer' && tag !== 'LI' && tag !== 'A') {
          const ur = vis.rectOf(up);
          if (seen.has(up) && (!isSmallIcon || (ur.width <= 84 && ur.height <= 84))) return true;
          if (!isSmallIcon && !up.querySelector(INTERACTIVE_ANCESTOR)) return true;
        }
        seen.add(el);
        raw.push(el);
      }
      return true;
    };

    const filter = makeElementFilter(vis);
    const walkedNodes = new Set();
    for (const root of allRoots) {
      for (const el of root.querySelectorAll(SEMANTIC)) {
        if (isIgnored(el) || seen.has(el)) continue;
        if (el.tagName === 'IFRAME') {
          const ivr = vis.visibleRect(el, 'viewport');
          if (ivr && (ivr[2] - ivr[0]) >= 24 && (ivr[3] - ivr[1]) >= 24) hasIframes = true;
        }
        seen.add(el);
        raw.push(el);
      }
      // Single-pass TreeWalker collects clickable items, scrollables, overlays, and page hints.
      let scanned = 0;
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, filter);
      for (let el; (el = walker.nextNode()) && scanned < 2200;) {
        walkedNodes.add(el);
        if (inspectWalkNode(el)) scanned++;
      }
      // Reserved 600-node scan budget for body-appended portals (including plain static React/AntD
      // wrapper `<div>`s whose children carry `position: absolute|fixed`), walked from tail backwards
      // so >2200-node tables early in body NEVER starve open dropdowns/popovers/modals!
      if (root === document && document.body?.children?.length) {
        let portalBudget = 600;
        const kids = document.body.children;
        for (let idx = kids.length - 1; idx >= 0 && portalBudget > 0; idx--) {
          const child = kids[idx];
          const childTag = upperTag(child);
          if (!child || isIgnored(child) || PRUNE_TAGS.has(childTag)) continue;
          const cst = vis.styleOf(child);
          if (cst.display === 'none' || cst.visibility === 'hidden') continue;
          const isPortalCandidate = !walkedNodes.has(child)
            || childTag === 'DIALOG'
            || child.hasAttribute('popover')
            || child.matches?.(OVERLAY_SELECTOR)
            || cst.position === 'fixed'
            || cst.position === 'absolute'
            || (idx > 0 && kids.length > 1);
          if (!isPortalCandidate) continue;
          if (!walkedNodes.has(child)) {
            walkedNodes.add(child);
            if (inspectWalkNode(child)) portalBudget--;
          }
          const pWalker = document.createTreeWalker(child, NodeFilter.SHOW_ELEMENT, filter);
          for (let pel; (pel = pWalker.nextNode()) && portalBudget > 0;) {
            if (walkedNodes.has(pel)) continue;
            walkedNodes.add(pel);
            if (inspectWalkNode(pel)) portalBudget--;
          }
        }
      }
    }

    const meaningfulFrame = isTop || (vw >= 240 && vh >= 180);
    const overlay = meaningfulFrame ? detectOverlay(allRoots, vis, vw, vh, floatingCandidates, semanticOverlays) : null;
    if (overlay && overlay.kind !== 'tooltip') {
      for (const li of overlay.el.querySelectorAll('li')) {
        if (seen.has(li) || isIgnored(li) || li.querySelector(INTERACTIVE_ANCESTOR)) continue;
        const lvr = vis.visibleRect(li, 'viewport');
        if (!lvr) continue;
        const txt = compact(li.innerText || li.textContent || '', 64);
        if (txt && txt.length <= 48 && (lvr[3] - lvr[1]) <= 64) {
          seen.add(li);
          raw.push(li);
        }
      }
    }
    const primary = meaningfulFrame ? findPrimaryScroller(scrollables, vw, vh) : null;
    if (meaningfulFrame) primaryScrollerRef = primary?.el ? new WeakRef(primary.el) : null;

    // Prioritize elements before maxItems cutoff:
    // Tier 0: active overlay items; Tier 1: main-content interactive controls; Tier 2: other main-content/central items; Tier 3: nav/header/aside/footer links.
    if (raw.length > maxItems || overlay) {
      const tiers = [[], [], [], []];
      for (const el of raw) {
        if (overlay && containsDeep(overlay.el, el)) {
          tiers[0].push(el);
          continue;
        }
        const inChrome = Boolean(el.closest?.('nav,header,footer,aside,[role=navigation],[role=banner],[role=contentinfo]'));
        const tag = el.tagName;
        const isFormOrBtn = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || tag === 'BUTTON'
          || el.getAttribute?.('role') === 'button' || el.getAttribute?.('role') === 'textbox' || el.isContentEditable;
        if (!inChrome && isFormOrBtn) tiers[1].push(el);
        else if (!inChrome) tiers[2].push(el);
        else tiers[3].push(el);
      }
      raw.length = 0;
      raw.push(...tiers[0], ...tiers[1], ...tiers[2], ...tiers[3]);
    }

    const semanticRank = (el, tag, role, href) => {
      if (tag === 'BUTTON' || tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') return 4;
      const roleLow = String(role || '').toLowerCase();
      if ((tag === 'A' && href) || (el.hasAttribute?.('role') && STRONG_ARIA_ROLES.has(roleLow))) return 3;
      if (tag === 'A' || tag === 'LABEL' || tag === 'SUMMARY' || tag === 'LI') return 2;
      if (tag === 'DIV' || tag === 'SPAN') return 1;
      return 0;
    };
    const rectSubsumed = (inner, outer) => (
      inner[0] >= outer[0] - 2
      && inner[1] >= outer[1] - 2
      && inner[0] + inner[2] <= outer[0] + outer[2] + 2
      && inner[1] + inner[3] <= outer[1] + outer[3] + 2
    );

    const items = [];
    const acceptedMeta = [];
    const overlayItemIds = [];
    let primaryScrollItemId = null;
    let unfilteredNonCanvasItems = 0;

    for (const el of raw) {
      if (items.length >= maxItems) break;
      const vr = vis.visibleRect(el, scope);
      if (!vr) continue;
      const [cl, ct, cr, cb] = vr;
      const rw = cr - cl, rh = cb - ct;
      const inView = cb > 0 && ct < vh && cr > 0 && cl < vw;
      if (scope === 'viewport' && !inView) continue;

      const st = vis.styleOf(el);
      const checkable = el.tagName === 'INPUT' && (el.type === 'checkbox' || el.type === 'radio');
      const disabled = Boolean(el.disabled || el.matches?.(':disabled') || el.getAttribute?.('aria-disabled') === 'true' || el.closest?.('[aria-disabled="true"]'));
      const isDisabledSemantic = disabled && (el.tagName === 'BUTTON' || el.tagName === 'INPUT' || el.getAttribute?.('role') === 'button');

      const hitPt = inView ? vis.findClickablePoint(el, vr, { checkable, isDisabledSemantic, fast: true }) : null;
      if (inView && !hitPt) continue;

      const isScroll = el !== document.scrollingElement
        && ((el.scrollHeight > el.clientHeight + 8 && /auto|scroll|overlay/.test(st.overflowY))
          || (el.scrollWidth > el.clientWidth + 8 && /auto|scroll|overlay/.test(st.overflowX)));
      if ((el.tagName === 'SPAN' || el.tagName === 'DIV') && !el.hasAttribute('role') && !el.isContentEditable && el.querySelector('button,a[href],input,textarea,select')) {
        if (!isScroll) continue;
      }

      const tag = upperTag(el);
      const clsStr = elementClassStr(el);
      const isSmallClickableIcon = st.cursor === 'pointer' && isSmallIconCandidate(el, tag, rw, rh, clsStr);
      const name = elementName(el, { width: rw, height: rh }) || (isSmallClickableIcon ? (inferIconGlyph(el, '') || 'icon') : '');
      if ((tag === 'DIV' || tag === 'SPAN') && !name && !isEditable(el) && !isScroll && !el.querySelector('svg,img,canvas') && !isSmallClickableIcon) {
        continue;
      }

      if (tag !== 'CANVAS') unfilteredNonCanvasItems++;
      const role = el.getAttribute('role') || (checkable ? el.type : tag.toLowerCase());
      const href = tag === 'A' ? compact(el.getAttribute('href') || '', 140) : '';
      if (query) {
        const hay = `${name} ${role} ${href} ${el.value || ''}`.toLowerCase();
        if (!hay.includes(query)) continue;
      }

      // Deduplicate nested wrapper duplicates (div/span/img/svg/i/a/li) sharing identical center
      // (<=2px), subsumed rect, and same normalized accessible name; keep stronger semantic tag.
      const rcx = (cl + cr) * 0.5;
      const rcy = (ct + cb) * 0.5;
      const normName = normAccName(name);
      const candRank = semanticRank(el, tag, role, href);
      const candRectRaw = [cl, ct, Math.max(0, rw), Math.max(0, rh)];
      const candClose = CLOSE_TEXT_RE.test(name) || CLOSE_ATTR_RE.test(elementHintStr(el)) || CLOSE_EXCLUDE_ATTR_RE.test(elementHintStr(el));
      let skipDup = false;
      let replaceIdx = -1;
      if (!isScroll) {
        for (let ai = 0; ai < acceptedMeta.length; ai++) {
          const prev = acceptedMeta[ai];
          if (prev.isScroll) continue;
          if (Math.abs(rcx - prev.rcx) > 2 || Math.abs(rcy - prev.rcy) > 2) continue;
          if (normName !== prev.normName) continue;
          if (candRank >= 4 && prev.rank >= 4) continue;
          const prevWrapsCand = containsDeep(prev.el, el);
          const candWrapsPrev = !prevWrapsCand && containsDeep(el, prev.el);
          if (!prevWrapsCand && !candWrapsPrev) continue;
          const subsumed = prevWrapsCand
            ? rectSubsumed(candRectRaw, prev.rectRaw)
            : rectSubsumed(prev.rectRaw, candRectRaw);
          if (!subsumed) continue;
          if (!normName) {
            if (Math.abs(rw - prev.rectRaw[2]) > 4 || Math.abs(rh - prev.rectRaw[3]) > 4) continue;
            if (candClose !== prev.isClose) continue;
          }
          if (candRank > prev.rank && DEDUP_WRAPPER_TAGS.has(prev.tag)) {
            replaceIdx = ai;
            break;
          }
          if (candRank <= prev.rank && DEDUP_WRAPPER_TAGS.has(tag)) {
            skipDup = true;
            break;
          }
        }
      }
      if (skipDup) continue;

      const row = rowEvidence(el, regions);
      if (row?.blocked) continue;
      const previous = nodes.get(elToId.get(el)) || elementMetaById.get(elToId.get(el));
      if (previous?.rowIdentity && previous.rowIdentity !== row?.identity) elToId.delete(el);
      const id = assignElementId(el, idOffset);
      const itemRect = [Math.round(cl), Math.round(ct), Math.round(Math.max(0, rw)), Math.round(Math.max(0, rh))];
      const cxp = hitPt ? Math.round(hitPt.x) : Math.round(rcx);
      const cyp = hitPt ? Math.round(hitPt.y) : Math.round(rcy);
      const inDataRowFlag = isInDataRow(el);
      const attrKey = elementAttrKey(el);
      const nodeMeta = {
        ref: new WeakRef(el),
        rowIdentity: row?.identity,
        stableKey: el.getAttribute('data-testid') || el.getAttribute('data-id') || '',
        tag: el.tagName,
        role,
        name,
        attrKey,
        rect: itemRect,
        cx: cxp,
        cy: cyp,
        inRow: inDataRowFlag,
        inDataRow: inDataRowFlag,
      };
      nodes.set(id, nodeMeta);
      recordElementMeta(id, {
        rowIdentity: row?.identity,
        stableKey: el.getAttribute('data-testid') || el.getAttribute('data-id') || '',
        tag: el.tagName,
        role,
        name,
        attrKey,
        rect: itemRect,
        cx: cxp,
        cy: cyp,
        inRow: inDataRowFlag,
        inDataRow: inDataRowFlag,
      });
      if (primary && !primary.isDocument && el === primary.el) primaryScrollItemId = id;
      const innerEdit = (!isNativeEditable(el) && isEditable(el)) ? resolveEditableNode(el) : null;
      const valSrc = innerEdit || el;
      const isPwd = valSrc.tagName === 'INPUT' && valSrc.type === 'password';
      const val = valSrc.tagName === 'SELECT'
        ? compact(valSrc.options?.[valSrc.selectedIndex]?.text || valSrc.value || '', 80)
        : (valSrc.isContentEditable ? compact(valSrc.innerText, 80)
          : (valSrc.tagName === 'INPUT' && !checkable && valSrc.type !== 'button' && valSrc.type !== 'submit'
            ? (isPwd ? '***' : compact(valSrc.value, 80))
            : (valSrc.tagName === 'TEXTAREA' ? compact(valSrc.value, 80) : '')));
      const checked = checkable ? Boolean(el.checked)
        : (el.getAttribute('aria-checked') === 'true' ? true
          : (el.getAttribute('aria-selected') === 'true' ? true : undefined));
      const expanded = el.getAttribute('aria-expanded');
      const inOverlay = Boolean(overlay && containsDeep(overlay.el, el));

      const entry = {
        id,
        role,
        name,
        x: cxp,
        y: cyp,
        rect: itemRect,
        inView,
      };
      if (val) entry.val = val;
      if (el.tagName === 'SELECT') {
        const optsList = Array.from(el.options || [])
          .filter(o => !o.disabled)
          .slice(0, 12)
          .map(o => compact(o.text || o.value, 40))
          .filter(Boolean);
        if (optsList.length) entry.opts = optsList;
      }
      if (checked !== undefined) entry.checked = checked;
      if (expanded === 'true' || expanded === 'false') entry.expanded = expanded === 'true';
      if (disabled) entry.disabled = true;
      if (isEditable(el)) entry.editable = true;
      if (isNonStandardPicker(el)) entry.picker = true;
      if (isScroll) {
        entry.scroll = true;
        const maxY = Math.max(0, Math.round(el.scrollHeight - el.clientHeight));
        if (maxY > 8) entry.scrollY = [Math.round(el.scrollTop), maxY];
      }
      if (href) entry.href = href;
      if (inOverlay) entry.inOverlay = true;
      if (el.tagName === 'CANVAS') entry.canvas = [el.width, el.height];

      const metaRec = {
        el,
        id,
        tag,
        normName,
        rcx,
        rcy,
        rectRaw: candRectRaw,
        rank: candRank,
        isScroll,
        isClose: candClose,
      };
      if (replaceIdx >= 0) {
        const prev = acceptedMeta[replaceIdx];
        const oi = overlayItemIds.indexOf(prev.id);
        if (oi >= 0) overlayItemIds.splice(oi, 1);
        items[replaceIdx] = entry;
        acceptedMeta[replaceIdx] = metaRec;
      } else {
        items.push(entry);
        acceptedMeta.push(metaRec);
      }
      if (inOverlay) overlayItemIds.push(id);
    }

    let text = '';
    if (maxText > 0) {
      const chunks = [];
      let used = 0, scannedTxt = 0;
      for (const root of allRoots) {
        const startNode = root === document ? (document.body || document.documentElement) : root;
        if (!startNode) continue;
        const walker = document.createTreeWalker(startNode, NodeFilter.SHOW_TEXT);
        for (let t; (t = walker.nextNode()) && scannedTxt++ < 8000 && used < maxText;) {
          const p = t.parentElement;
          if (!p || isIgnored(p)) continue;
          const pt = p.tagName;
          if (pt === 'SCRIPT' || pt === 'STYLE' || pt === 'NOSCRIPT') continue;
          const s = compact(t.nodeValue, 400);
          if (!s) continue;
          if (scope === 'viewport' && !vis.visibleRect(p, 'viewport')) continue;
          chunks.push(s);
          used += s.length + 1;
        }
      }
      text = chunks.join('\n').slice(0, maxText);
    }

    const pEl = primary?.el || document.scrollingElement || document.documentElement;
    const isDoc = !primary || primary.isDocument;
    const sy = Math.round(isDoc ? scrollY : (pEl?.scrollTop || 0));
    const sx = Math.round(isDoc ? scrollX : (pEl?.scrollLeft || 0));
    const sw = Math.round(pEl?.scrollWidth || vw);
    const sh = Math.round(pEl?.scrollHeight || vh);
    const ch = Math.round(isDoc ? vh : (pEl?.clientHeight || vh));
    const maxY = Math.max(0, sh - ch);

    const hasOpaqueContainers = rootMeta.strongOpaqueCount > 0
      || (unfilteredNonCanvasItems < 10 && rootMeta.styledOpaqueCount > 0)
      || (unfilteredNonCanvasItems < 6 && rootMeta.sparseOpaqueCount > 0);

    const out = {
      url: location.href,
      title: document.title || '',
      readyState: document.readyState,
      viewport: [vw, vh, window.devicePixelRatio || 1],
      scroll: [sx, sy, sw, sh],
      scrollInfo: {
        y: sy,
        maxY,
        viewH: ch,
        totalH: sh,
        moreBelow: Math.max(0, maxY - sy),
        containerId: primaryScrollItemId,
      },
      cursor: hasPos ? [Math.round(cx), Math.round(cy)] : null,
      focused: focusedInfo(),
      hasIframes,
      hasCustomElements: rootMeta.hasCustomElements,
      hasOpaqueContainers,
      maxId: items.reduce((m, it) => Math.max(m, it.id), monotonicId),
      items,
      text,
      observeMs: Math.round(performance.now() - started),
    };
    // A list that was already busy before the action (e.g. a live sidebar)
    // must not consume the extra settle budget for unrelated input.
    observedResults = [];
    for (const [el, state] of regions) {
      if (!state?.loading) observedResults.push(new WeakRef(el));
    }
    const pending = Array.from(regions.values()).find(s => s?.needsApply || s?.loading);
    if (pending) {
      out.loadingHint = { ...pending, hint: pending.needsApply
        ? '筛选与已加载结果不同，请先应用筛选或查询，再按新编号操作。'
        : '列表正在更新，旧行不可操作。请等待结果区更新。' };
    }
    if (isTop) {
      out.screenMetrics = [
        Number(window.screenX ?? window.screenLeft ?? 0) || 0,
        Number(window.screenY ?? window.screenTop ?? 0) || 0,
        Number(window.outerWidth) || 0,
        Number(window.outerHeight) || 0,
        vw,
        vh,
        window.devicePixelRatio || 1,
      ];
      const ag = detectAuthGate(allRoots, vis, preAuth);
      if (ag) out.authGate = ag;
      const lh = detectLoadingHint(allRoots, vis, preLoading);
      if (lh) out.loadingHint = { ...lh, ...out.loadingHint };
      const pdf = detectPdfInfo();
      if (pdf) out.pdfInfo = pdf;
      const vg = detectVirtualGrid(allRoots, vis, preGrids, scrollables);
      if (vg) out.virtualGrid = vg;
    }
    if (window.visualViewport && window.visualViewport.scale > 1.001) {
      out.visualViewport = [
        window.visualViewport.offsetLeft,
        window.visualViewport.offsetTop,
        window.visualViewport.width || (vw / window.visualViewport.scale),
        window.visualViewport.height || (vh / window.visualViewport.scale),
      ];
    }
    if (overlay) {
      out.overlay = {
        kind: overlay.kind,
        rect: overlay.rect,
        hasConfirm: overlay.hasConfirm,
        itemCount: overlayItemIds.length,
        outsidePoint: overlay.outsidePoint,
      };
      if (Array.isArray(overlay.closePoint) && overlay.closePoint.length === 2) {
        out.overlay.closePoint = overlay.closePoint;
      }
    }
    lastObservedNonConfirmOverlay = Boolean(
      overlay && !overlay.hasConfirm && NON_CONFIRM_POPOVER_KINDS.has(overlay.kind),
    );
    return out;
  }

  // -------------------- O(1) Target Resolver, 160px Auto-Heal & Late-Bound Locator --------------------
  function computedRole(el) {
    if (!el || el.nodeType !== 1) return '';
    const checkable = el.tagName === 'INPUT' && (el.type === 'checkbox' || el.type === 'radio');
    return (el.getAttribute('role') || (checkable ? el.type : el.tagName.toLowerCase())).toLowerCase();
  }

  function healDisconnectedEntry(id, entry) {
    if (!entry) return null;
    const hasAttr = Boolean(entry.attrKey);
    const sameStableKey = el => !entry.stableKey ||
      (el.getAttribute('data-testid') || el.getAttribute('data-id')) === entry.stableKey;
    const wantNorm = normAccName(entry.name);
    const hasName = wantNorm.length >= 1;
    if (!hasAttr && !hasName) return null;

    const vw = innerWidth || 1, vh = innerHeight || 1;
    const vis = createVisHelper(vw, vh);
    const allRoots = collectRoots();
    const oldCx = Number.isFinite(entry.cx)
      ? entry.cx
      : (entry.rect ? (entry.rect[0] + entry.rect[2] * 0.5) : null);
    const oldCy = Number.isFinite(entry.cy)
      ? entry.cy
      : (entry.rect ? (entry.rect[1] + entry.rect[3] * 0.5) : null);
    const wantRole = (entry.role || '').toLowerCase();
    const wantTag = String(entry.tag || '').toUpperCase();

    const bindHealed = (healed) => {
      const numId = Number(id);
      const hr = vis.rectOf(healed);
      const hRect = [Math.round(hr.left), Math.round(hr.top), Math.round(Math.max(0, hr.width)), Math.round(Math.max(0, hr.height))];
      const hCx = Math.round(hr.left + hr.width * 0.5);
      const hCy = Math.round(hr.top + hr.height * 0.5);
      const inDataRowFlag = isInDataRow(healed);
      const updated = {
        ...entry,
        ref: new WeakRef(healed),
        tag: healed.tagName,
        role: computedRole(healed) || entry.role,
        rect: hRect,
        cx: hCx,
        cy: hCy,
        inRow: inDataRowFlag,
        inDataRow: inDataRowFlag,
      };
      nodes.set(numId, updated);
      recordElementMeta(numId, {
        tag: updated.tag,
        role: updated.role,
        name: updated.name,
        attrKey: updated.attrKey,
        stableKey: updated.stableKey,
        rowIdentity: updated.rowIdentity,
        rect: hRect,
        cx: hCx,
        cy: hCy,
        inRow: inDataRowFlag,
        inDataRow: inDataRowFlag,
      });
      elToId.set(healed, numId);
      return healed;
    };

    // Pass 1: Tight <=36px mid-batch in-place DOM remount heal (covers both SEMANTIC controls
    // and cursor:pointer div/span controls like table sort headers).
    const blockDestructiveRow = Boolean(entry.inDataRow) && DESTRUCTIVE_ROW_RE.test(entry.name || '');
    if (hasName && oldCx !== null && oldCy !== null && !blockDestructiveRow) {
      const tight = [];
      const tSeen = new Set();
      const checkTight = (cand) => {
        if (!cand || !cand.isConnected || tSeen.has(cand) || isIgnored(cand)) return;
        tSeen.add(cand);
        const cTag = upperTag(cand);
        const cRole = computedRole(cand);
        if (cTag !== wantTag && cRole !== wantRole) return;
        const vr = vis.visibleRect(cand, 'all');
        if (!vr) return;
        const cxp = (vr[0] + vr[2]) * 0.5, cyp = (vr[1] + vr[3]) * 0.5;
        if (Math.hypot(cxp - oldCx, cyp - oldCy) > 36) return;
        const cName = normAccName(elementName(cand, { width: vr[2] - vr[0], height: vr[3] - vr[1] }));
        if (cName !== wantNorm || !sameStableKey(cand)) return;
        if (entry.rowIdentity && rowEvidence(cand)?.identity !== entry.rowIdentity) return;
        tight.push({ el: cand, exactTag: cTag === wantTag });
      };
      const filter = makeElementFilter(vis);
      for (const root of allRoots) {
        for (const cand of root.querySelectorAll(SEMANTIC)) checkTight(cand);
        const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, filter);
        let n, budget = 0;
        while ((n = walker.nextNode()) && ++budget < 2200) {
          if (tSeen.has(n)) continue;
          const st = vis.styleOf(n);
          if (st.cursor === 'pointer' && n.childElementCount <= 6) checkTight(n);
        }
      }
      if (tight.length === 1) return bindHealed(tight[0].el);
      if (tight.length > 1) {
        const byTag = tight.filter(m => m.exactTag);
        const pool = byTag.length >= 1 ? byTag : tight;
        if (pool.length === 1) return bindHealed(pool[0].el);
        // Collapse nested wrapper + inner node chain to its outermost match if all lie in one subtree.
        const rootsOnly = pool.filter(m => !pool.some(o => o.el !== m.el && containsDeep(o.el, m.el)));
        if (rootsOnly.length === 1) return bindHealed(rootsOnly[0].el);
      }
    }

    // Pass 2: Wider 160px unique-match auto-heal for shifted non-row semantic controls.
    if (entry.inRow || (!hasAttr && wantNorm.length < 2)) return null;
    const matches = [];
    const seen = new Set();
    for (const root of allRoots) {
      for (const cand of root.querySelectorAll(SEMANTIC)) {
        if (seen.has(cand) || isIgnored(cand)) continue;
        seen.add(cand);
        if (upperTag(cand) !== wantTag && computedRole(cand) !== wantRole) continue;
        const vr = vis.visibleRect(cand, 'all');
        if (!vr) continue;
        if (!sameStableKey(cand)) continue;
        const candAttr = elementAttrKey(cand);
        const attrMatch = hasAttr && candAttr === entry.attrKey;
        const nameMatch = wantNorm.length >= 2 && normAccName(elementName(cand, { width: vr[2] - vr[0], height: vr[3] - vr[1] })) === wantNorm;
        if (hasAttr ? (!attrMatch && !nameMatch) : !nameMatch) continue;
        if (oldCx !== null && oldCy !== null) {
          const cxp = (vr[0] + vr[2]) * 0.5, cyp = (vr[1] + vr[3]) * 0.5;
          if (Math.hypot(cxp - oldCx, cyp - oldCy) > 160) continue;
        }
        matches.push(cand);
        if (matches.length > 1) return null;
      }
    }
    if (matches.length !== 1) return null;
    return bindHealed(matches[0]);
  }

  function getEntryElement(id) {
    if (id === undefined || id === null) return null;
    const numId = Number(id);
    const entry = nodes.get(numId) || elementMetaById.get(numId);
    if (!entry) return null;
    let el = entry.ref?.deref();
    if (!el || !el.isConnected) {
      el = healDisconnectedEntry(numId, entry);
    }
    return el && el.isConnected ? el : null;
  }

  function roleMatchesSpec(el, wantRole, inOverlay) {
    if (!wantRole) return 2;
    const want = wantRole.toLowerCase().trim();
    const cur = computedRole(el);
    if (cur === want) return 2;
    const tag = el.tagName;
    if (want === 'button' && (tag === 'BUTTON' || (tag === 'INPUT' && (el.type === 'button' || el.type === 'submit')))) return 2;
    if (want === 'textbox') {
      if (isNativeEditable(el) || cur === 'searchbox') return 2;
      if (cur === 'combobox') return 1;
      return 0;
    }
    if (want === 'link' && tag === 'A') return 2;
    if (want === 'option' && (cur === 'menuitem' || tag === 'OPTION' || (inOverlay && (tag === 'LI' || getComputedStyle(el).cursor === 'pointer')))) return 1;
    if (want === 'menuitem' && (cur === 'option' || (inOverlay && (tag === 'LI' || getComputedStyle(el).cursor === 'pointer')))) return 1;
    return 0;
  }

  async function locateTarget(spec = {}, actionKind = '') {
    keepAlive();
    const wantRole = typeof spec.role === 'string' ? spec.role.trim() : '';
    const wantName = typeof spec.name === 'string' ? spec.name.trim() : '';
    const wantSel = typeof spec.selector === 'string' ? spec.selector.trim() : '';
    const exact = Boolean(spec.exact);
    const timeoutMs = clamp(Number(spec.timeoutMs ?? 900), 0, 5000);
    const deadline = performance.now() + timeoutMs;

    const findOnce = () => {
      const vw = innerWidth || 1, vh = innerHeight || 1;
      const vis = createVisHelper(vw, vh);
      const allRoots = collectRoots();
      const floating = scanFloatingCandidates(allRoots, vis, vw, vh);
      const ov = detectOverlay(allRoots, vis, vw, vh, floating);
      const candidates = [];
      const seen = new Set();

      const consider = (el) => {
        if (!el || seen.has(el) || isIgnored(el)) return;
        seen.add(el);
        const vr = vis.visibleRect(el, 'all');
        if (!vr) return;
        const rw = vr[2] - vr[0], rh = vr[3] - vr[1];
        if (rw < 4 || rh < 4) return;
        const inOverlay = Boolean(ov?.el && containsDeep(ov.el, el));
        const rScore = roleMatchesSpec(el, wantRole, inOverlay);
        if (wantRole && rScore === 0) return;

        let nameTierScore = 200;
        if (wantName) {
          const nm = elementName(el, { width: rw, height: rh });
          const txt = compact(el.innerText || el.textContent || '', 120);
          const ph = compact(el.getAttribute?.('placeholder') || '', 120);
          const aria = compact(el.getAttribute?.('aria-label') || '', 120);
          const wantLow = wantName.toLowerCase();
          const nmLow = nm.toLowerCase();
          const txtLow = txt.toLowerCase();
          const phLow = ph.toLowerCase();
          const ariaLow = aria.toLowerCase();
          if (nm === wantName || txt === wantName || ph === wantName || aria === wantName) {
            nameTierScore = 400;
          } else if (nmLow === wantLow || txtLow === wantLow || phLow === wantLow || ariaLow === wantLow) {
            nameTierScore = 350;
          } else if (!exact && (nmLow.includes(wantLow) || txtLow.includes(wantLow) || phLow.includes(wantLow) || ariaLow.includes(wantLow))) {
            const isPrefix = nmLow.startsWith(wantLow) || txtLow.startsWith(wantLow) || phLow.startsWith(wantLow);
            nameTierScore = isPrefix ? 80 : 40;
          } else {
            return;
          }
        }

        const inView = vr[3] > 0 && vr[1] < vh && vr[2] > 0 && vr[0] < vw;
        const inChrome = Boolean(el.closest?.('nav,header,aside,footer,[role=navigation],[role=banner],[role=contentinfo]'));
        // Strict hierarchy:
        //   1) Active overlay elements (+1000) ALWAYS outrank background elements;
        //   2) Exact name match (+350..400) STRICTLY outranks prefix/substring match (+40..80);
        //   3) Exact role (+60), viewport visibility (+15), main content (+10), tighter box tie-breaker.
        const score = (inOverlay ? 1000 : 0)
          + nameTierScore
          + rScore * 30
          + (inView ? 15 : 0)
          + (!inChrome ? 10 : 0)
          - Math.min(8, (rw * rh) / 50000);
        candidates.push({ el, vr, rw, rh, score, tier: (inOverlay ? 1000 : 0) + nameTierScore + rScore * 30 });
      };

      // Always scan active overlay subtree first so body-tail portals are never missed by tree-walk budgets!
      if (!wantSel && ov?.el) {
        for (const el of ov.el.querySelectorAll(SEMANTIC)) consider(el);
        const ovWalker = document.createTreeWalker(ov.el, NodeFilter.SHOW_ELEMENT, makeElementFilter(vis));
        let on, oBudget = 0;
        while ((on = ovWalker.nextNode()) && ++oBudget < 600) {
          if (seen.has(on)) continue;
          const st = vis.styleOf(on);
          if (st.cursor === 'pointer' && on.childElementCount <= 6) consider(on);
        }
      }

      for (const root of allRoots) {
        if (wantSel) {
          let list;
          try { list = root.querySelectorAll(wantSel); } catch (e) {
            return { error: `target.selector 无效：${e?.message || e}` };
          }
          for (const el of list) consider(el);
        } else {
          for (const el of root.querySelectorAll(SEMANTIC)) consider(el);
          const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, makeElementFilter(vis));
          let n, budget = 0;
          while ((n = walker.nextNode()) && ++budget < 1600) {
            if (seen.has(n)) continue;
            const st = vis.styleOf(n);
            if (st.cursor === 'pointer' && n.childElementCount <= 6) consider(n);
          }
        }
      }
      if (!candidates.length) return null;
      candidates.sort((a, b) => b.score - a.score);
      const first = candidates[0];
      if ((wantName || wantSel || wantRole) && candidates.some(c => c.tier === first.tier
          && !containsDeep(first.el, c.el) && !containsDeep(c.el, first.el))) {
        return { error: 'TARGET_BLOCKED: 多个目标同等匹配，未操作。请按行上下文选择唯一编号，或用更具体的 selector' };
      }
      return candidates[0];
    };

    let waitingRow = null;
    for (;;) {
      const hit = findOnce();
      if (hit?.error) throw Error(hit.error);
      if (hit?.el) {
        const el = hit.el;
        const row = rowEvidence(el);
        // The caller supplied a live selector. Re-run the whole match after
        // loading; never carry the old DOM object across a refresh.
        if (waitingRow && (waitingRow.key !== row?.key || waitingRow.label !== row?.label)) {
          throw Error('TARGET_BLOCKED: 等待期间目标行已变化，请按最新行标识重新定位');
        }
        const disabled = (actionKind === 'click' || actionKind === 'type') && isNativeDisabled(el);
        if ((row?.loading || disabled) && performance.now() < deadline) {
          if (row) waitingRow = row;
          await pause(Math.min(35, deadline - performance.now()));
          continue;
        }
        if (row?.blocked) throw Error('TARGET_BLOCKED: ' + row.blocked);
        if (disabled) {
          throw Error('TARGET_BLOCKED: 匹配的控件仍禁用，未操作');
        }
        const previous = nodes.get(elToId.get(el)) || elementMetaById.get(elToId.get(el));
        if (previous?.rowIdentity && previous.rowIdentity !== row?.identity) elToId.delete(el);
        const id = assignElementId(el, 0);
        const role = computedRole(el);
        const name = elementName(el, { width: hit.rw, height: hit.rh });
        const locRect = [Math.round(hit.vr[0]), Math.round(hit.vr[1]), Math.round(hit.rw), Math.round(hit.rh)];
        const locCx = Math.round(hit.vr[0] + hit.rw * 0.5);
        const locCy = Math.round(hit.vr[1] + hit.rh * 0.5);
        const locAttrKey = elementAttrKey(el);
        const locInRow = isInDataRow(el);
        nodes.set(id, {
          ref: new WeakRef(el),
          rowIdentity: row?.identity,
          stableKey: el.getAttribute('data-testid') || el.getAttribute('data-id') || '',
          tag: el.tagName,
          role,
          name,
          attrKey: locAttrKey,
          rect: locRect,
          cx: locCx,
          cy: locCy,
          inRow: locInRow,
          inDataRow: locInRow,
        });
        recordElementMeta(id, {
          rowIdentity: row?.identity,
          stableKey: el.getAttribute('data-testid') || el.getAttribute('data-id') || '',
          tag: el.tagName,
          role,
          name,
          attrKey: locAttrKey,
          rect: locRect,
          cx: locCx,
          cy: locCy,
          inRow: locInRow,
          inDataRow: locInRow,
        });
        const resolved = await resolve(id, actionKind);
        return { ...resolved, id };
      }
      if (performance.now() >= deadline) break;
      await pause(45);
    }
    return {
      ok: false,
      notFound: true,
      reason: `未找到匹配目标 (${JSON.stringify({ role: wantRole || undefined, name: wantName || undefined, selector: wantSel || undefined })})`,
    };
  }

  function isModalBlocker(blocker, targetEl, vw, vh) {
    if (!blocker || blocker.nodeType !== 1 || containsDeep(blocker, targetEl)) return false;
    const tr = targetEl.getBoundingClientRect?.();
    const targetArea = tr ? Math.max(1, tr.width * tr.height) : 1;
    for (let n = blocker, d = 0; n && n !== document.body && n !== document.documentElement && d < 6; n = parentOf(n), d++) {
      if (containsDeep(n, targetEl)) return false;
      const st = getComputedStyle(n);
      const op = parseFloat(st.opacity);
      if (Number.isFinite(op) && op < 0.25) return false;
      const tag = upperTag(n);
      const role = (n.getAttribute?.('role') || '').toLowerCase();
      if (tag === 'DIALOG' || role === 'dialog' || role === 'alertdialog' || n.getAttribute?.('aria-modal') === 'true') {
        return true;
      }
      const r = n.getBoundingClientRect?.();
      if (!r || r.width < 16 || r.height < 16) continue;
      const area = r.width * r.height;
      if (st.position === 'fixed' && area >= vw * vh * 0.6) return true;
      if (n.matches?.(OVERLAY_SELECTOR) && (st.position === 'fixed' || st.position === 'absolute') && area >= Math.max(4000, targetArea * 1.5)) {
        return true;
      }
    }
    return false;
  }

  async function resolve(id, actionKind = '') {
    keepAlive();
    const origEntry = nodes.get(Number(id)) || elementMetaById.get(Number(id));
    const origEl = origEntry?.ref?.deref();
    let el = getEntryElement(id);
    // Async validation may temporarily disable a button or remount a field.
    // Retry only the lookup. The original row identity and ambiguity checks
    // still apply, and no input is replayed during this interval.
    if (origEntry && (actionKind === 'click' || actionKind === 'type')) {
      const deadline = performance.now() + 350;
      while (performance.now() < deadline && (el ? isNativeDisabled(el)
          : (!origEntry.inDataRow && !DESTRUCTIVE_ROW_RE.test(origEntry.name || '')))) {
        if (el) checkRow(el, origEntry);
        await pause(35);
        el = getEntryElement(id);
      }
    }
    const entry = nodes.get(Number(id));
    if (!el || !el.isConnected) throw Error(`元素 [${id}] 已消失或页面已变化，请重新查看视图`);
    checkRow(el, entry);
    const sameConnectedNode = Boolean(origEl && origEl === el && origEl.isConnected);
    const notes = [];
    const st = getComputedStyle(el);
    if (st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse' || el.inert) {
      throw Error(`元素 [${id}] 当前不可见`);
    }
    if (actionKind === 'click' || actionKind === 'type') {
      if (isNativeDisabled(el)) {
        throw Error(`元素 [${id}] 当前处于禁用状态（disabled），无法操作`);
      }
      if (isAriaDisabled(el)) {
        notes.push('aria-disabled');
      }
    }
    const isReadOnly = el.tagName !== 'SELECT' && Boolean(
      el.readOnly
      || el.getAttribute?.('aria-readonly') === 'true'
      || el.closest?.('[aria-readonly="true"]')
    );
    if (actionKind === 'type' && isReadOnly) {
      throw Error(`元素 [${id}] 当前为只读状态（readonly），无法输入`);
    }
    if ((actionKind === 'click' || actionKind === 'type') && !isEditable(el) && el.tagName !== 'SELECT') {
      const checkableNow = el.tagName === 'INPUT' && (el.type === 'checkbox' || el.type === 'radio');
      const curRole = el.getAttribute('role') || (checkableNow ? el.type : el.tagName.toLowerCase());
      if (entry.role && curRole !== entry.role) {
        if (sameConnectedNode) {
          notes.push(`role ${entry.role}->${curRole}`);
          entry.role = curRole;
        } else {
          throw Error(`元素 [${id}] 类型已变化（原 ${entry.role} -> 现 ${curRole}），请重新查看视图`);
        }
      }
      if (entry.name.length >= 2) {
        const curName = elementName(el);
        const norm = s => s.toLowerCase().replace(/\d+/g, '').replace(/\s+/g, ' ').trim();
        const oldLow = entry.name.toLowerCase();
        const curLow = curName.toLowerCase();
        const oldCore = norm(entry.name);
        const curCore = norm(curName);
        const coreMatches = oldCore.length >= 2 && curCore.length >= 2 && (curCore.includes(oldCore) || oldCore.includes(curCore));
        if (curName.length >= 2 && !curLow.includes(oldLow) && !oldLow.includes(curLow) && !coreMatches) {
          if (sameConnectedNode) {
            notes.push(`label "${entry.name.slice(0, 24)}"->"${curName.slice(0, 24)}"`);
            entry.name = curName;
          } else {
            throw Error(`元素 [${id}] 内容已变化（原 "${entry.name.slice(0, 30)}" -> 现 "${curName.slice(0, 30)}"），请重新查看视图`);
          }
        }
      }
    }

    // Bounded geometry stability wait ONLY when the element itself has a running CSS animation/transition
    if (!document.hidden && (actionKind === 'click' || actionKind === 'type')) {
      const running = el.getAnimations?.().some(a => a.playState === 'running');
      if (running) {
        let prev = el.getBoundingClientRect();
        const deadline = performance.now() + 160;
        for (let i = 0; i < 6 && performance.now() < deadline; i++) {
          await nextFrame();
          const cur = el.getBoundingClientRect();
          if (Math.abs(cur.left - prev.left) <= 1.5 && Math.abs(cur.top - prev.top) <= 1.5
              && Math.abs(cur.width - prev.width) <= 1.5 && Math.abs(cur.height - prev.height) <= 1.5) {
            break;
          }
          prev = cur;
        }
      }
    }

    const checkable = el.tagName === 'INPUT' && (el.type === 'checkbox' || el.type === 'radio');
    let vw = innerWidth || 1, vh = innerHeight || 1;
    let vis = createVisHelper(vw, vh);
    let clip = vis.ancestorClip(parentOf(el));
    let best = clip ? vis.findClickablePoint(el, clip, { checkable, isDisabledSemantic: false, fast: false }) : null;

    if (!best) {
      el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
      await nextFrame();
      vw = innerWidth || 1; vh = innerHeight || 1;
      vis = createVisHelper(vw, vh);
      clip = vis.ancestorClip(parentOf(el));
      best = clip ? vis.findClickablePoint(el, clip, { checkable, isDisabledSemantic: false, fast: false }) : null;
      // Sticky header/footer nudge: if still covered by a top/bottom sticky/fixed bar, scroll past it!
      if (!best) {
        const rr = el.getBoundingClientRect();
        const mx = clamp((rr.left + rr.right) * 0.5, 1, Math.max(1, vw - 1));
        const my = clamp((rr.top + rr.bottom) * 0.5, 1, Math.max(1, vh - 1));
        const blk = hitDeep(mx, my);
        if (blk && !containsDeep(el, blk)) {
          let bar = blk;
          for (let d = 0; bar && bar !== document.body && d < 5; bar = parentOf(bar), d++) {
            const bst = vis.styleOf(bar);
            if (bst.position === 'sticky' || bst.position === 'fixed') break;
          }
          if (bar && bar !== document.body) {
            const br = bar.getBoundingClientRect();
            let nudgeY = 0;
            if (br.top <= 12 && br.bottom < vh * 0.6 && rr.top < br.bottom) {
              nudgeY = -(br.bottom - rr.top + 24);
            } else if (br.bottom >= vh - 12 && br.top > vh * 0.4 && rr.bottom > br.top) {
              nudgeY = (rr.bottom - br.top + 24);
            }
            if (nudgeY !== 0) {
              let scroller = null;
              for (let p = parentOf(el); p && p !== document.documentElement && p !== document.body; p = parentOf(p)) {
                if (isScrollableOnAxis(p, 'y')) { scroller = p; break; }
              }
              if (scroller) scroller.scrollBy({ top: nudgeY, behavior: 'instant' });
              else window.scrollBy({ top: nudgeY, behavior: 'instant' });
              await nextFrame();
              vis = createVisHelper(vw, vh);
              clip = vis.ancestorClip(parentOf(el));
              best = clip ? vis.findClickablePoint(el, clip, { checkable, isDisabledSemantic: false, fast: false }) : null;
            }
          }
        }
      }
    }

    let r = el.getBoundingClientRect();
    const assocLabel = checkable ? (el.closest('label') || el.labels?.[0] || null) : null;
    if (!best && checkable && (r.width < 2 || r.height < 2) && assocLabel) {
      r = assocLabel.getBoundingClientRect();
    }
    if (r.width <= 0 || r.height <= 0) throw Error(`元素 [${id}] 当前不可见`);
    const cl = clamp(r.left, 0, vw), ct = clamp(r.top, 0, vh);
    const cr = clamp(r.right, 0, vw), cb = clamp(r.bottom, 0, vh);
    if (entry) entry.rect = [Math.round(cl), Math.round(ct), Math.round(Math.max(0, cr - cl)), Math.round(Math.max(0, cb - ct))];

    if (!best) {
      const mx = (cl + cr) * 0.5, my = (ct + cb) * 0.5;
      if (actionKind === 'click' || actionKind === 'type') {
        const blocker = hitDeep(mx, my);
        if (blocker && !containsDeep(el, blocker) && !(assocLabel && containsDeep(assocLabel, blocker))) {
          if (isModalBlocker(blocker, el, vw, vh)) {
            throw Error(`元素 [${id}] 当前被上层弹层遮挡，请先用 op="dismiss" 关闭浮层或重新查看视图`);
          }
          notes.push('partial-overlap');
        }
      }
      best = { x: mx, y: my };
    }
    // Scrolling or animation frames can synchronously recycle a virtualized row.
    if (!el.isConnected) throw Error(`元素 [${id}] 已消失或页面已变化，请重新查看视图`);
    checkRow(el, entry);
    const innerEd = actionKind === 'type' ? resolveEditableNode(el) : null;
    const typeNode = innerEd || el;
    const activeNow = actionKind === 'type' ? activeDeep() : null;
    const alreadyFocused = Boolean(
      isTop
      && actionKind === 'type'
      && activeNow
      && activeNow.tagName !== 'IFRAME'
      && activeNow.tagName !== 'FRAME'
      && (activeNow === typeNode || containsDeep(typeNode, activeNow)),
    );
    return {
      x: best.x,
      y: best.y,
      rect: [cl, ct, Math.max(0, cr - cl), Math.max(0, cb - ct)],
      tag: el.tagName.toLowerCase(),
      inputType: typeNode.tagName === 'INPUT' ? (typeNode.type || 'text').toLowerCase() : '',
      role: el.getAttribute('role') || el.tagName.toLowerCase(),
      name: elementName(el, r),
      editable: isEditable(el),
      isRichEditor: isRichEditor(typeNode),
      password: typeNode.tagName === 'INPUT' && typeNode.type === 'password',
      ...(entry.rowIdentity ? { guardedRow: true } : {}),
      ...(notes.length ? { note: notes.join('; ') } : {}),
      ...(actionKind === 'type' ? { currentValue: readEditableValue(id, true), alreadyFocused } : {}),
    };
  }

  function setDateLikeValue(id, rawText) {
    keepAlive();
    const orig = id !== undefined && id !== null ? getEntryElement(id) : null;
    const el = resolveEditableNode(orig) || orig || activeDeep();
    if (!el || el.tagName !== 'INPUT') return { ok: false, reason: 'not-input' };
    if (el.disabled || el.readOnly) throw Error('日期/时间输入框不可编辑');
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set;
    const val = String(rawText ?? '');
    if (setter) setter.call(el, val);
    else el.value = val;
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return { ok: true, value: el.value };
  }

  function readEditableValue(id, strictId = false) {
    const active = activeDeep();
    if (id !== undefined && id !== null) {
      const orig = getEntryElement(id);
      const native = resolveEditableNode(orig);
      const el = native || (!strictId && active && isNativeEditable(active) ? active : null);
      if (!el || !el.isConnected) return null;
      return el.isContentEditable ? (el.innerText || '') : ('value' in el ? String(el.value ?? '') : null);
    }
    const el = resolveEditableNode(active);
    if (!el || !el.isConnected) return null;
    return el.isContentEditable ? (el.innerText || '') : ('value' in el ? String(el.value ?? '') : null);
  }

  function verifyTyped(id, expectedText, wasCleared, beforeVal, isSubmit = false) {
    const active = activeDeep();
    const bound = id !== undefined && id !== null;
    const orig = bound ? getEntryElement(id) : null;
    if (bound && !orig) return { ok: false, focused: false, matched: false, reason: '原输入目标已失效，先核对当前内容' };
    if (orig) checkRow(orig, nodes.get(Number(id)));
    const el = (orig ? resolveEditableNode(orig) : null)
      || (active && isNativeEditable(active) && (!orig || containsDeep(orig, active) || active === orig) ? active : null)
      || (id === undefined || id === null ? resolveEditableNode(active) : null)
      || orig
      || active;
    if (!el || !el.isConnected) {
      return { ok: false, focused: false, matched: false, reason: '输入后目标元素已消失或失去焦点' };
    }
    const focused = Boolean(active && (active === el || containsDeep(el, active))
      && (bound || !unnumberedEditor || unnumberedEditor.deref() === el));
    const isPwd = el.tagName === 'INPUT' && el.type === 'password';
    const rawVal = el.isContentEditable ? (el.innerText || '') : ('value' in el ? String(el.value ?? '') : null);
    if (rawVal === null) {
      const isRootActive = !active || active === document.body || active === document.documentElement;
      if (isSubmit || !focused || isRootActive) {
        return {
          ok: false,
          focused,
          matched: false,
          actual: null,
          reason: isSubmit && focused && !isRootActive
            ? 'submit=true 要求可验证的输入值，目标无标准 value 属性'
            : '输入后目标未获得有效焦点且无标准 value 属性',
        };
      }
      return {
        ok: true,
        softWarn: true,
        focused,
        matched: false,
        actual: null,
        reason: orig ? '目标无标准 value 属性，已派发输入' : '焦点无标准 value 属性，已派发输入',
      };
    }
    const exp = String(expectedText ?? '');
    const hasBefore = typeof beforeVal === 'string';
    const normalizeLines = s => s.replace(/\r\n/g, '\n');
    const matched = wasCleared
      ? normalizeLines(rawVal) === normalizeLines(exp)
      : hasBefore && exp.length > 0 && normalizeLines(rawVal) === normalizeLines(beforeVal + exp);
    // A partial match, a format mask or an auto-cleared suggestion does not
    // authorize Enter. Focus can move while the input event is being handled.
    if (isSubmit && (!matched || !focused)) {
      return { ok: false, focused, matched, reason: '输入值或焦点未确认，未按回车。请先核对现状，勿重复输入' };
    }
    // Reject controlled inputs whose non-empty pre-existing value stayed strictly unchanged
    // when both clear and insertText silently failed.
    const unchangedStale = hasBefore && beforeVal.length > 0 && rawVal === beforeVal;
    const rich = isRichEditor(el);
    const firstExpLine = exp.split(/\r?\n/).map(s => s.trim()).find(Boolean) || '';
    const richMatched = rich && focused && (
      (firstExpLine.length > 0 && rawVal.includes(firstExpLine))
      || (hasBefore && rawVal !== beforeVal)
    );
    // Tag/chip comboboxes often convert typed text into a chip and clear the <input> immediately.
    const isCombobox = el.getAttribute?.('role') === 'combobox'
      || orig?.getAttribute?.('role') === 'combobox'
      || Boolean(el.getAttribute?.('aria-autocomplete'));
    const chipAutoCleared = isCombobox && exp.length > 0 && focused && rawVal.length === 0 && hasBefore && beforeVal.length === 0;
    // Allow masked/formatted inputs (e.g. phone/currency) as long as focus stayed, value is non-empty,
    // and it did not remain stuck on the exact pre-existing value.
    const ok = matched || richMatched || chipAutoCleared || (focused && exp.length > 0 && rawVal.length > 0 && !unchangedStale);
    return {
      ok,
      focused,
      matched,
      softWarn: ok && (!matched || !focused),
      canRepair: !isSubmit && focused && !isPwd && wasCleared && !rich && rawVal === '' && !isCombobox,
      actual: isPwd ? '***' : compact(rawVal, 100),
      reason: ok ? '' : (focused
        ? (unchangedStale
          ? `输入值未变化（仍为旧值 "${isPwd ? '***' : compact(rawVal, 40)}"）`
          : `输入值未生效（当前值 "${isPwd ? '***' : compact(rawVal, 40)}"）`)
        : '焦点被页面转移，输入未写入目标输入框'),
    };
  }

  function findFileInput(selector, id) {
    keepAlive();
    const isValidFile = el => el instanceof HTMLInputElement && el.type === 'file' && !el.disabled && !el.matches?.(':disabled');
    if (id !== undefined && id !== null) {
      const el = getEntryElement(id);
      if (!el || !el.isConnected) throw Error(`元素 [${id}] 已消失，请重新查看视图`);
      if (isValidFile(el)) return el;
      if (el.tagName === 'LABEL' && isValidFile(el.control)) return el.control;
      const inside = el.querySelector?.('input[type=file]:not([disabled])') || el.shadowRoot?.querySelector?.('input[type=file]:not([disabled])');
      if (isValidFile(inside)) return inside;
      let p = el.parentElement;
      for (let d = 0; d < 2 && p && p !== document.body; d++, p = p.parentElement) {
        const near = p.querySelectorAll('input[type=file]:not([disabled])');
        if (near.length === 1 && isValidFile(near[0])) return near[0];
      }
      return null;
    }
    const roots = collectRoots();
    const found = [];
    const seen = new Set();
    const sel = (typeof selector === 'string' && selector.trim()) ? selector.trim() : 'input[type=file]:not([disabled])';
    for (const root of roots) {
      let ns;
      try { ns = root.querySelectorAll(sel); } catch (e) { throw Error(`selector 无效：${e?.message || e}`); }
      for (const n of ns) {
        if (!seen.has(n)) { seen.add(n); found.push(n); }
      }
    }
    const valid = found.filter(isValidFile);
    if (valid.length === 1) return valid[0];
    if (valid.length === 0) return null;
    throw Error(`匹配到 ${valid.length} 个 file input，请提供更精确的 selector 或元素 id`);
  }

  function quickState() {
    const vw = innerWidth || 1, vh = innerHeight || 1;
    const pEl = primaryScrollerRef?.deref();
    const usePrimary = pEl && pEl.isConnected && pEl !== document.scrollingElement && pEl !== document.documentElement && pEl !== document.body;
    return {
      url: location.href,
      scrollX: Math.round(usePrimary ? pEl.scrollLeft : scrollX),
      scrollY: Math.round(usePrimary ? pEl.scrollTop : scrollY),
      vw,
      vh,
      focused: focusedInfo(),
    };
  }

  // Native <select> option matcher (triggered when op="type" targets a <select> element).
  function selectOption(id, rawText) {
    keepAlive();
    const el = (id !== undefined && id !== null ? nodes.get(Number(id))?.ref?.deref() : null) || activeDeep();
    if (!el || el.tagName !== 'SELECT') return null;
    const needle = String(rawText ?? '').trim();
    const nLow = needle.toLowerCase();
    const opts = Array.from(el.options || []).filter(o => !o.disabled);
    const match = opts.find(o => o.value === needle)
      || opts.find(o => compact(o.text, 120) === needle)
      || opts.find(o => compact(o.text, 120).toLowerCase() === nLow || o.value.toLowerCase() === nLow)
      || (nLow ? opts.find(o => compact(o.text, 120).toLowerCase().includes(nLow)) : null);
    if (!match) {
      const avail = opts.slice(0, 10).map(o => `"${compact(o.text || o.value, 32)}"`).join(', ');
      throw Error(`下拉框无匹配选项 "${needle}"；可选值：${avail}`);
    }
    const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value')?.set;
    if (setter) setter.call(el, match.value);
    else el.value = match.value;
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return { selected: compact(match.text || match.value, 60), value: compact(el.value, 60) };
  }

  function focusEditableTarget(id) {
    if (id !== undefined && id !== null) {
      const orig = getEntryElement(id);
      const target = resolveEditableNode(orig);
      if (target) {
        const active = activeDeep();
        if (active !== target && !containsDeep(target, active)) {
          try { target.focus({ preventScroll: true }); } catch { try { target.focus(); } catch {} }
        }
        const now = activeDeep();
        return Boolean(now && (now === target || containsDeep(target, now)));
      }
      return Boolean(orig && containsDeep(orig, activeDeep()) && isNativeEditable(activeDeep()));
    }
    const active = activeDeep();
    if (isNativeEditable(active)) return true;
    const inner = resolveEditableNode(active);
    if (inner) {
      try { inner.focus({ preventScroll: true }); } catch { try { inner.focus(); } catch {} }
      return isNativeEditable(activeDeep()) || activeDeep() === inner;
    }
    return false;
  }

  // Keep coordinate-only typing bound to the element that actually got focus.
  // An input handler may move focus to a second field between clear and insert.
  let unnumberedEditor = null;
  function hasInputFocus(id) {
    const active = activeDeep();
    if (!active) return false;
    const orig = id == null ? unnumberedEditor?.deref() : getEntryElement(id);
    if (!orig) return false;
    if (id != null) checkRow(orig, nodes.get(Number(id)));
    const ed = resolveEditableNode(orig) || orig;
    return active === ed || containsDeep(ed, active);
  }

  async function waitEditableFocus(id = null, maxMs = 90) {
    keepAlive();
    const deadline = performance.now() + clamp(Number(maxMs) || 0, 0, 500);
    for (;;) {
      if (focusEditableTarget(id)) break;
      if (performance.now() >= deadline) break;
      await pause(15);
    }
    const orig = (id !== undefined && id !== null) ? getEntryElement(id) : null;
    const active = activeDeep();
    const ed = id == null ? resolveEditableNode(active)
      : resolveEditableNode(orig) || (orig && containsDeep(orig, active) ? resolveEditableNode(active) : null);
    const focused = Boolean(ed && active && (active === ed || containsDeep(ed, active)));
    if (id == null) unnumberedEditor = focused ? new WeakRef(ed) : null;
    const currentValue = ed
      ? (ed.isContentEditable ? (ed.innerText || '') : ('value' in ed ? String(ed.value ?? '') : null))
      : null;
    return {
      focused,
      currentValue,
      isRichEditor: Boolean(ed && isRichEditor(ed)),
      tag: ed?.tagName?.toLowerCase() || '',
    };
  }

  function fallbackSetInputValue(id, rawText, append = false) {
    keepAlive();
    const orig = (id !== undefined && id !== null) ? getEntryElement(id) : null;
    const el = resolveEditableNode(id == null ? activeDeep() : orig);
    if (!el || !hasInputFocus(id) || el !== activeDeep() || !el.isConnected || el.disabled || el.readOnly
        || el.type === 'password' || append || el.value !== '') return { ok: false };
    if (orig) checkRow(orig, nodes.get(Number(id)));
    const val = String(rawText ?? '');
    if (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') {
      const next = val;
      const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
      if (setter) setter.call(el, next);
      else el.value = next;
      try { el.dispatchEvent(new InputEvent('beforeinput', { bubbles: true, cancelable: true, data: val, inputType: 'insertText' })); } catch {}
      el.dispatchEvent(new InputEvent('input', { bubbles: true, data: val, inputType: 'insertText' }));
      el.dispatchEvent(new Event('change', { bubbles: true }));
      return { ok: true, value: el.value };
    }
    return { ok: false };
  }

  // Fallback clear for controlled React/Vue/AntD inputs and contenteditable editors.
  function ensureCleared() {
    const el = activeDeep();
    if (!el || el.disabled || el.readOnly) return false;
    if ((el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') && typeof el.value === 'string' && el.value.length > 0) {
      const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
      if (setter) setter.call(el, '');
      else el.value = '';
      el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'deleteContentBackward' }));
      return true;
    }
    if (el.isContentEditable && (el.innerText || '').trim().length > 0) {
      const rich = isRichEditor(el);
      try {
        const sel = window.getSelection();
        const range = document.createRange();
        range.selectNodeContents(el);
        sel?.removeAllRanges();
        sel?.addRange(range);
        document.execCommand?.('delete');
      } catch {}
      if ((el.innerText || '').trim().length > 0) {
        if (rich) {
          // Never assign el.textContent = '' on ProseMirror/Slate/Lexical/CodeMirror (corrupts internal model!).
          try {
            el.dispatchEvent(new InputEvent('beforeinput', { bubbles: true, cancelable: true, inputType: 'deleteContentBackward' }));
          } catch {}
        } else {
          el.textContent = '';
          el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'deleteContentBackward' }));
        }
      }
      return true;
    }
    return false;
  }

  // -------------------- Pre-Armed Action Epoch & Smart Cursor-Ignoring DOM Quiet --------------------
  let actionEpoch = null;

  function beginActionEpoch() {
    if (actionEpoch?.obs) {
      try { actionEpoch.obs.disconnect(); } catch {}
    }
    const now = performance.now();
    const state = { started: now, lastChange: now, sawChange: false, obs: null };
    if (document.documentElement) {
      const obs = new MutationObserver(records => {
        for (const rec of records) {
          const target = rec.target?.nodeType === 1 ? rec.target : rec.target?.parentElement;
          if (target && !isIgnored(target)) {
            state.sawChange = true;
            state.lastChange = performance.now();
            break;
          }
        }
      });
      try {
        obs.observe(document.documentElement, { subtree: true, childList: true, attributes: true, characterData: true });
        state.obs = obs;
      } catch {}
    }
    actionEpoch = state;
    return true;
  }

  function waitQuiet(quietMs = 80, maxMs = 600, fastNoChangeMs = 0, preState = null) {
    return new Promise(resolve => {
      if (!document.documentElement) { resolve({ quiet: true, changed: false, ms: 0 }); return; }
      const started = performance.now();
      let lastChange = preState?.sawChange ? preState.lastChange : started;
      let sawChange = Boolean(preState?.sawChange);
      let settled = false;
      let timer = 0;
      const finish = (quiet) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        obs.disconnect();
        resolve({ quiet, changed: sawChange, ms: Math.round(performance.now() - started) });
      };
      const schedule = () => {
        clearTimeout(timer);
        const now = performance.now();
        const elapsed = now - started;
        if (elapsed >= maxMs) { finish(false); return; }
        const targetQuiet = (!sawChange && fastNoChangeMs > 0) ? Math.min(quietMs, fastNoChangeMs) : quietMs;
        const waitFor = Math.min(Math.max(10, targetQuiet - (now - lastChange)), Math.max(10, maxMs - elapsed));
        timer = setTimeout(() => {
          const n2 = performance.now();
          const tq = (!sawChange && fastNoChangeMs > 0) ? Math.min(quietMs, fastNoChangeMs) : quietMs;
          if ((n2 - lastChange) >= tq) finish(true);
          else if ((n2 - started) >= maxMs) finish(false);
          else schedule();
        }, waitFor);
      };
      const obs = new MutationObserver(records => {
        for (const rec of records) {
          const target = rec.target?.nodeType === 1 ? rec.target : rec.target?.parentElement;
          if (target && !isIgnored(target)) {
            sawChange = true;
            lastChange = performance.now();
            schedule();
            break;
          }
        }
      });
      obs.observe(document.documentElement, { subtree: true, childList: true, attributes: true, characterData: true });
      schedule();
    });
  }

  async function awaitActionSettle(quietMs = 65, maxMs = 450, fastNoChangeMs = 28, busyBudgetMs = 0) {
    const pre = actionEpoch;
    actionEpoch = null;
    if (pre?.obs) {
      try { pre.obs.disconnect(); } catch {}
    }
    const started = performance.now();
    const res = await waitQuiet(quietMs, maxMs, fastNoChangeMs, pre);
    // Spend the remaining settle budget only on a previously observed, busy
    // result container. A pending filter needs an action, not more waiting.
    if (res.changed && !document.hidden && observedResults.length) {
      const stillLoading = el => el?.isConnected && isChildElVisible(document, el) && resultState(el)?.loading;
      const busy = observedResults.map(ref => ref.deref()).filter(stillLoading);
      const budget = Math.max(maxMs, busyBudgetMs);
      while (busy.length && performance.now() - started < budget) {
        await pause(Math.min(40, budget - (performance.now() - started)));
        if (!busy.some(stillLoading)) break;
      }
      res.ms = Math.round(performance.now() - started);
    }
    if (res.changed && !document.hidden) {
      try {
        const remBudget = Math.min(150, Math.max(0, maxMs - (res.ms || 0)));
        if (remBudget > 0 && typeof document.getAnimations === 'function') {
          const pending = [];
          let maxRem = 0;
          for (const a of document.getAnimations()) {
            if (!a || a.playState !== 'running' || !a.finished?.then) continue;
            const el = a.effect?.target;
            if (!el || isIgnored(el)) continue;
            const timing = a.effect.getComputedTiming?.();
            if (!timing || timing.iterations !== 1) continue;
            const rate = Number(a.playbackRate ?? 1);
            if (!Number.isFinite(rate) || rate === 0) continue;
            const curTime = Number(a.currentTime ?? 0);
            const rem = rate > 0
              ? (Number(timing.endTime) - curTime) / rate
              : curTime / -rate;
            if (!Number.isFinite(rem) || rem <= 0 || rem > 150) continue;
            const isFadeOrMove = typeof a.transitionProperty === 'string'
              ? (a.transitionProperty === 'opacity' || a.transitionProperty === 'transform')
              : Boolean(a.effect.getKeyframes?.().some(k => k && ('opacity' in k || 'transform' in k)));
            if (!isFadeOrMove) continue;
            let floating = false;
            for (let n = el, d = 0; n && n !== document.body && n !== document.documentElement && d < 3; n = parentOf(n), d++) {
              const p = getComputedStyle(n)?.position;
              if (n.matches?.(OVERLAY_SELECTOR) || p === 'fixed' || p === 'absolute') { floating = true; break; }
            }
            if (!floating) continue;
            pending.push(a.finished);
            if (rem > maxRem) maxRem = rem;
          }
          if (pending.length) {
            const cap = Math.min(remBudget, Math.ceil(maxRem) + 20);
            await new Promise(resolve => {
              const t = setTimeout(resolve, cap);
              Promise.allSettled(pending).then(() => { clearTimeout(t); resolve(); });
            });
          }
        }
      } catch {}
      await nextFrame();
    }
    return res;
  }

  function hasConflictingWaitUntilText(text, goneText) {
    if (typeof text !== 'string' || typeof goneText !== 'string') return false;
    const t = text.trim().toLowerCase();
    const g = goneText.trim().toLowerCase();
    if (!t || !g) return false;
    if (t === g || t.includes(g)) return true;
    const idx = g.indexOf(t);
    if (idx !== -1) {
      const prefix = g.slice(0, idx).trimEnd();
      const isNegation = /^(?:not|no|non-?|un|in|dis|未|不|无|非)$/.test(prefix)
        || /(?:^|\s)(?:not|no)$/.test(prefix);
      if (!isNegation) return true;
    }
    return false;
  }

  function isChildElVisible(doc, el) {
    if (!el || isIgnored(el)) return false;
    try {
      if (el.checkVisibility?.({ opacityProperty: true, visibilityProperty: true }) === false) return false;
      const cs = doc?.defaultView?.getComputedStyle?.(el);
      if (cs && (cs.display === 'none' || cs.visibility === 'hidden' || cs.visibility === 'collapse')) return false;
      const r = el.getBoundingClientRect?.();
      if (r && (r.width <= 0 || r.height <= 0)) return false;
    } catch {}
    return true;
  }

  function inspectIframes(maxDepth = 3) {
    const sameOriginDocs = [];
    let hasAnyIframe = false;
    let hasCrossOriginIframe = false;
    const seen = new Set([document]);
    const walkRoot = (root, ownerDoc, depth) => {
      if (!root || depth > maxDepth) return;
      let frames;
      try { frames = root.querySelectorAll?.('iframe, frame') || []; } catch { return; }
      for (const fr of frames) {
        if (sameOriginDocs.length >= 16) break;
        if (!fr || fr.hasAttribute?.('data-nova-ignore')) continue;
        try {
          const cs = ownerDoc?.defaultView?.getComputedStyle?.(fr)
            || (typeof getComputedStyle === 'function' ? getComputedStyle(fr) : null);
          if (cs && (cs.display === 'none' || cs.visibility === 'hidden' || cs.visibility === 'collapse')) continue;
        } catch {}
        try {
          const r = fr.getBoundingClientRect?.();
          if (r && (r.width <= 0 || r.height <= 0)) continue;
        } catch {}
        hasAnyIframe = true;
        let childDoc = null;
        try { childDoc = fr.contentDocument || null; } catch { childDoc = null; }
        if (!childDoc) {
          hasCrossOriginIframe = true;
          continue;
        }
        try {
          const srcAttr = String(fr.getAttribute?.('src') || '').trim();
          const childHref = String(childDoc.location?.href || '');
          if (srcAttr && !/^about:/i.test(srcAttr) && !/^javascript:/i.test(srcAttr) && childHref === 'about:blank') {
            hasCrossOriginIframe = true;
          }
        } catch {
          hasCrossOriginIframe = true;
        }
        if (seen.has(childDoc)) continue;
        seen.add(childDoc);
        sameOriginDocs.push(childDoc);
        walkRoot(childDoc, childDoc, depth + 1);
      }
    };
    let topRoots;
    try { topRoots = collectRoots(); } catch { topRoots = [document]; }
    for (const r of topRoots) {
      walkRoot(r, document, 0);
    }
    return { topRoots, sameOriginDocs, hasAnyIframe, hasCrossOriginIframe };
  }

  function normWaitText(s) {
    return String(s || '').replace(/\s+/g, ' ').trim();
  }

  function textMatches(haystack, needle) {
    if (!needle) return true;
    if (!haystack) return false;
    if (haystack.includes(needle)) return true;
    const nh = normWaitText(haystack);
    const nn = normWaitText(needle);
    return Boolean(nn) && nh.includes(nn);
  }

  function collectVisibleControlText(roots, sameOriginDocs) {
    const values = [], placeholders = [];
    const scan = (root, doc) => {
      let els;
      try { els = root?.querySelectorAll?.('input, textarea') || []; } catch { return; }
      for (const el of els) {
        if (!el || isIgnored(el)) continue;
        const t = String(el.type || '').toLowerCase();
        if (t === 'hidden' || t === 'password') continue;
        if (doc && !isChildElVisible(doc, el)) continue;
        const val = typeof el.value === 'string' ? el.value.trim() : '';
        if (val) { values.push(val); continue; }
        const ph = typeof el.getAttribute === 'function'
          ? String(el.getAttribute('placeholder') || '').trim()
          : String(el.placeholder || '').trim();
        if (ph) placeholders.push(ph);
      }
    };
    for (const r of roots) scan(r, document);
    for (const d of sameOriginDocs) scan(d, d);
    return { values: values.join('\n'), placeholders: placeholders.join('\n') };
  }

  // ShadowRoot has no innerText. textContent also includes hidden nodes and CSS.
  function visibleShadowText(root) {
    const chunks = [];
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    const range = document.createRange();
    for (let t; (t = walker.nextNode());) {
      const parent = t.parentElement || root.host;
      if (!parent || isIgnored(parent) || parent.closest?.('script,style,noscript,template')) continue;
      if (!t.nodeValue?.trim() || parent.checkVisibility?.({ opacityProperty: true, visibilityProperty: true }) === false) continue;
      range.selectNodeContents(t);
      if (range.getClientRects().length) chunks.push(t.nodeValue);
    }
    return chunks.join(' ');
  }

  async function waitUntilInPage(spec = {}, timeoutMs = 5000) {
    keepAlive();
    const rawWait = timeoutMs == null ? 5000 : Number(timeoutMs);
    const maxWait = clamp(Number.isFinite(rawWait) ? rawWait : 5000, 0, 30000);
    const started = performance.now();
    if (hasConflictingWaitUntilText(spec.text, spec.goneText)) {
      const phase1Budget = Math.min(600, Math.floor(maxWait / 4));
      if (phase1Budget > 0) {
        await waitUntilInPage({ text: spec.text }, phase1Budget);
      }
      const rem = Math.max(0, maxWait - (performance.now() - started));
      const phase2Spec = { ...spec };
      delete phase2Spec.text;
      const p2 = await waitUntilInPage(phase2Spec, rem);
      return { ...p2, ms: Math.round(performance.now() - started), twoPhase: true };
    }
    // Reuse roots only within this probe. A later mutation may attach a new shadow tree.
    const evalOnce = () => checkExpect(spec);
    const initialFrames = inspectIframes();
    const first = checkExpect(spec, initialFrames);
    if (first.ok || maxWait <= 0 || first.hasCrossOriginIframe) {
      return { ...first, ms: Math.round(performance.now() - started) };
    }

    return new Promise(resolve => {
      let done = false;
      let lastRes = first;
      const observers = [];
      let pollTimer = 0;
      let deadlineTimer = 0;
      let checkQueued = false;

      const cleanup = () => {
        clearInterval(pollTimer);
        clearTimeout(deadlineTimer);
        for (const o of observers) { try { o.disconnect(); } catch {} }
        window.removeEventListener('popstate', scheduleCheck);
        window.removeEventListener('hashchange', scheduleCheck);
      };

      const finish = (res) => {
        if (done) return;
        done = true;
        cleanup();
        resolve({ ...res, ms: Math.round(performance.now() - started) });
      };

      function runCheck() {
        checkQueued = false;
        if (done) return;
        lastRes = evalOnce();
        if (lastRes.ok || lastRes.hasCrossOriginIframe) finish(lastRes);
      }

      function scheduleCheck() {
        if (done || checkQueued) return;
        checkQueued = true;
        queueMicrotask(runCheck);
      }

      for (const r of [...initialFrames.topRoots, ...initialFrames.sameOriginDocs]) {
        const target = r.documentElement || r;
        if (!target) continue;
        const obs = new MutationObserver(scheduleCheck);
        try {
          obs.observe(target, { subtree: true, childList: true, attributes: true, characterData: true });
          observers.push(obs);
        } catch {}
      }
      window.addEventListener('popstate', scheduleCheck, { passive: true });
      window.addEventListener('hashchange', scheduleCheck, { passive: true });
      pollTimer = setInterval(runCheck, 120);
      deadlineTimer = setTimeout(() => {
        lastRes = evalOnce();
        finish(lastRes);
      }, Math.max(0, maxWait - (performance.now() - started)));
    });
  }

  // -------------------- Expect / WaitUntil / HTML5 Drag / Virtual List Collector --------------------
  function checkExpect(spec = {}, frameInfo = inspectIframes()) {
    keepAlive();
    const checks = [];
    let allOk = true;
    const allRoots = frameInfo.topRoots;
    const sameOriginDocs = frameInfo.sameOriginDocs;
    if (typeof spec.urlContains === 'string' && spec.urlContains) {
      let pass = location.href.includes(spec.urlContains);
      if (!pass && sameOriginDocs.length > 0) {
        pass = sameOriginDocs.some(d => {
          try { return String(d.location?.href || '').includes(spec.urlContains); } catch { return false; }
        });
      }
      checks.push({ kind: 'urlContains', expected: spec.urlContains, actual: location.href, ok: pass });
      if (!pass) allOk = false;
    }
    if (typeof spec.selector === 'string' && spec.selector) {
      let found = false;
      try {
        const vis = createVisHelper(innerWidth || 1, innerHeight || 1);
        for (const root of allRoots) {
          for (const el of root.querySelectorAll(spec.selector)) {
            if (!isIgnored(el) && vis.visibleRect(el, 'all')) { found = true; break; }
          }
          if (found) break;
        }
        if (!found && sameOriginDocs.length > 0) {
          for (const doc of sameOriginDocs) {
            for (const el of doc.querySelectorAll(spec.selector)) {
              if (isChildElVisible(doc, el)) { found = true; break; }
            }
            if (found) break;
          }
        }
      } catch (e) {
        return {
          ok: false,
          checks: [{ kind: 'selector', ok: false, error: String(e?.message || e) }],
          detail: `selector 无效：${e?.message || e}`,
          hasIframes: frameInfo.hasAnyIframe,
        };
      }
      checks.push({ kind: 'selector', expected: spec.selector, ok: found });
      if (!found) allOk = false;
    }
    let pageText = '';
    if (typeof spec.text === 'string' || typeof spec.goneText === 'string') {
      pageText = document.body?.innerText || document.documentElement?.innerText || '';
      if (sameOriginDocs.length > 0) {
        const extra = [];
        for (const doc of sameOriginDocs) {
          try {
            const t = doc.body?.innerText || doc.documentElement?.innerText || '';
            if (t) extra.push(t);
          } catch {}
        }
        if (extra.length > 0) pageText = pageText ? `${pageText}\n${extra.join('\n')}` : extra.join('\n');
      }
    }
    let controls, shadowText;
    const matchesVisibleText = (needle, includePlaceholder) => {
      if (textMatches(pageText, needle)) return true;
      if (allRoots.length > 1) {
        shadowText ??= allRoots.slice(1).map(visibleShadowText).join('\n');
        if (textMatches(shadowText, needle)) return true;
      }
      controls ??= collectVisibleControlText(allRoots, sameOriginDocs);
      // Placeholder hints can locate an empty field, but aren't actual field content.
      return textMatches(controls.values, needle)
        || (includePlaceholder && textMatches(controls.placeholders, needle));
    };
    if (typeof spec.text === 'string' && spec.text) {
      const pass = matchesVisibleText(spec.text, true);
      checks.push({ kind: 'text', expected: spec.text, ok: pass });
      if (!pass) allOk = false;
    }
    if (typeof spec.goneText === 'string' && spec.goneText) {
      const pass = !matchesVisibleText(spec.goneText, false);
      checks.push({ kind: 'goneText', expected: spec.goneText, ok: pass });
      if (!pass) allOk = false;
    }
    if (typeof spec.value === 'string') {
      const actual = readEditableValue(spec.id ?? null);
      const pass = actual !== null && (actual === spec.value || actual.includes(spec.value));
      checks.push({ kind: 'value', expected: spec.value, actual, ok: pass });
      if (!pass) allOk = false;
    }
    const failed = checks.filter(c => !c.ok).map(c => `${c.kind}=${JSON.stringify(c.expected)}`);
    return {
      ok: allOk,
      checks,
      detail: allOk ? 'all checks passed' : `未满足：${failed.join(', ')}`,
      hasIframes: frameInfo.hasAnyIframe,
      ...(frameInfo.hasCrossOriginIframe ? { hasCrossOriginIframe: true } : {}),
    };
  }

  function isHtml5Draggable(id, x, y) {
    let el = (id !== undefined && id !== null) ? getEntryElement(id) : null;
    if ((!el || !el.isConnected) && Number.isFinite(x) && Number.isFinite(y)) el = hitDeep(x, y);
    if (!el) return false;
    return Boolean(el.draggable === true || el.getAttribute?.('draggable') === 'true' || el.closest?.('[draggable="true"]'));
  }

  async function html5DragDrop(srcId, x1, y1, dstId, x2, y2, durMs = 220) {
    keepAlive();
    let src = (srcId !== undefined && srcId !== null) ? getEntryElement(srcId) : null;
    if ((!src || !src.isConnected) && Number.isFinite(x1) && Number.isFinite(y1)) src = hitDeep(x1, y1);
    if (src && !src.draggable && src.getAttribute?.('draggable') !== 'true' && src.closest?.('[draggable="true"]')) {
      src = src.closest('[draggable="true"]');
    }
    let dst = (dstId !== undefined && dstId !== null) ? getEntryElement(dstId) : null;
    if ((!dst || !dst.isConnected) && Number.isFinite(x2) && Number.isFinite(y2)) dst = hitDeep(x2, y2);
    if (!src || !dst) return { ok: false, reason: '未找到拖拽起点或终点元素' };

    const sx = Number.isFinite(x1) ? x1 : (src.getBoundingClientRect().left + src.getBoundingClientRect().width * 0.5);
    const sy = Number.isFinite(y1) ? y1 : (src.getBoundingClientRect().top + src.getBoundingClientRect().height * 0.5);
    const tx = Number.isFinite(x2) ? x2 : (dst.getBoundingClientRect().left + dst.getBoundingClientRect().width * 0.5);
    const ty = Number.isFinite(y2) ? y2 : (dst.getBoundingClientRect().top + dst.getBoundingClientRect().height * 0.5);
    const totalDur = clamp(Number(durMs) || 220, 0, 1500);
    glideDrag(sx, sy, tx, ty, totalDur);

    const dt = new DataTransfer();
    try { dt.effectAllowed = 'all'; dt.dropEffect = 'move'; } catch {}
    const mkDrag = (type, x, y) => new DragEvent(type, {
      bubbles: true, cancelable: true, composed: true, clientX: x, clientY: y, screenX: x, screenY: y, dataTransfer: dt,
    });
    const mkPtr = (Ctor, type, x, y, buttons) => new Ctor(type, {
      bubbles: true, cancelable: true, composed: true, clientX: x, clientY: y, button: 0, buttons,
    });

    try { src.dispatchEvent(mkPtr(PointerEvent, 'pointermove', sx, sy, 0)); } catch {}
    src.dispatchEvent(mkPtr(MouseEvent, 'mousemove', sx, sy, 0));
    try { src.dispatchEvent(mkPtr(PointerEvent, 'pointerdown', sx, sy, 1)); } catch {}
    src.dispatchEvent(mkPtr(MouseEvent, 'mousedown', sx, sy, 1));
    src.dispatchEvent(mkDrag('dragstart', sx, sy));
    if (!dt.types || dt.types.length === 0) {
      try { dt.setData('text/plain', src.id || compact(src.innerText || src.textContent || 'drag', 80)); } catch {}
    }

    const dx = tx - sx, dy = ty - sy;
    const dist = Math.hypot(dx, dy);
    const nx = dist > 1 ? -dy / dist : 0;
    const ny = dist > 1 ? dx / dist : 0;
    const arcAmp = Math.min(8, dist * 0.025);
    const steps = 6;
    let lastOver = null;
    const stepPause = (!document.hidden && totalDur > 0) ? clamp(Math.round(totalDur / (steps + 1)), 12, 34) : 0;
    for (let i = 1; i <= steps; i++) {
      const p = i / steps;
      const ease = p * p * (3 - 2 * p);
      const arc = i === steps ? 0 : Math.sin(Math.PI * p) * arcAmp;
      const px = i === steps ? tx : (sx + dx * ease + nx * arc);
      const py = i === steps ? ty : (sy + dy * ease + ny * arc);
      src.dispatchEvent(mkDrag('drag', px, py));
      const over = (i === steps && dst?.isConnected) ? dst : (hitDeep(px, py) || dst);
      if (over && over !== lastOver) {
        over.dispatchEvent(mkDrag('dragenter', px, py));
        if (lastOver?.isConnected) lastOver.dispatchEvent(mkDrag('dragleave', px, py));
        lastOver = over;
      }
      if (over) over.dispatchEvent(mkDrag('dragover', px, py));
      if (stepPause > 0) await pause(stepPause);
    }

    const finalDst = ((dstId !== undefined && dstId !== null) ? getEntryElement(dstId) : null) || hitDeep(tx, ty) || dst;
    if (finalDst && finalDst !== lastOver) {
      finalDst.dispatchEvent(mkDrag('dragenter', tx, ty));
    }
    if (finalDst) finalDst.dispatchEvent(mkDrag('dragover', tx, ty));
    if (!document.hidden && totalDur > 0) await pause(24);
    if (finalDst) finalDst.dispatchEvent(mkDrag('drop', tx, ty));
    src.dispatchEvent(mkDrag('dragend', tx, ty));
    if (finalDst) {
      try { finalDst.dispatchEvent(mkPtr(PointerEvent, 'pointerup', tx, ty, 0)); } catch {}
      finalDst.dispatchEvent(mkPtr(MouseEvent, 'mouseup', tx, ty, 0));
    }
    dragFx('end', tx, ty);
    return { ok: true, mode: 'html5' };
  }

  async function collectList(spec = {}) {
    keepAlive();
    const maxItems = clamp(Number(spec.maxItems) || 200, 1, 2000);
    const defaultScrolls = Math.max(25, Math.min(90, Math.ceil(maxItems / 5)));
    const maxScrolls = clamp(Number(spec.maxScrolls) || defaultScrolls, 1, 160);
    let container = null;
    if (spec.id !== undefined && spec.id !== null) {
      container = getEntryElement(spec.id);
    } else if (typeof spec.containerSelector === 'string' && spec.containerSelector.trim()) {
      try { container = document.querySelector(spec.containerSelector.trim()); } catch (e) { throw Error(`containerSelector 无效：${e?.message || e}`); }
    } else {
      container = document.querySelector('.ag-body-viewport,[role=grid],[role=treegrid]') || primaryScrollerRef?.deref() || null;
      if (!container || !container.isConnected || (!isScrollableOnAxis(container, 'y') && (document.scrollingElement?.scrollHeight || innerHeight) <= (innerHeight || 1) + 16)) {
        const vw = innerWidth || 1, vh = innerHeight || 1;
        const vis = createVisHelper(vw, vh);
        const allRoots = collectRoots();
        let best = null;
        for (const root of allRoots) {
          const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, makeElementFilter(vis));
          let n, budget = 0;
          while ((n = walker.nextNode()) && ++budget < 2000) {
            if (!isScrollableOnAxis(n, 'y')) continue;
            const vr = vis.visibleRect(n, 'viewport');
            if (!vr) continue;
            const area = (vr[2] - vr[0]) * (vr[3] - vr[1]);
            if (!best || area > best.area) best = { el: n, area };
          }
        }
        container = best?.el || document.scrollingElement || document.documentElement;
      }
    }
    const isDoc = !container || container === document.scrollingElement || container === document.documentElement || container === document.body;
    const autoStep = isDoc
      ? Math.max(160, Math.round((innerHeight || 600) * 0.8))
      : Math.max(100, Math.round((container.clientHeight || 400) * 0.82));
    const scrollStep = spec.scrollStep !== undefined && spec.scrollStep !== null
      ? clamp(Number(spec.scrollStep) || autoStep, 80, 2400)
      : clamp(autoStep, 80, 2400);
    const searchRoot = isDoc ? (document.body || document.documentElement) : container;
    const explicitSel = (typeof spec.itemSelector === 'string' && spec.itemSelector.trim()) ? spec.itemSelector.trim() : '';
    const defaultSel = '[role=row],[role=listitem],.ag-row,tbody tr,li';
    const fallbackSel = '[data-row-id],[data-index],[row-id],[row-index],[aria-rowindex],[class*="row" i],[class*="item" i]';
    const seen = new Map();

    const resolveRows = () => {
      if (explicitSel) {
        try { return searchRoot.querySelectorAll(explicitSel); } catch (e) { throw Error(`itemSelector 无效：${e?.message || e}`); }
      }
      const primaryList = searchRoot.querySelectorAll(defaultSel);
      if (primaryList.length > 0) return primaryList;
      const fbList = searchRoot.querySelectorAll(fallbackSel);
      if (fbList.length > 0) return fbList;
      // Positioned-spacer virtualized children fallback
      if (!isDoc) {
        const inner = Array.from(container.children).find(c => c.scrollHeight > container.clientHeight * 1.5 && c.childElementCount > 0) || container;
        return Array.from(inner.children).filter(c => {
          const r = c.getBoundingClientRect();
          return r.height >= 16 && r.height <= 220;
        });
      }
      return [];
    };

    let renderedRowCount = 0;
    const harvest = () => {
      let added = 0;
      const list = resolveRows();
      renderedRowCount = list.length;
      for (const el of list) {
        if (seen.size >= maxItems) break;
        if (isIgnored(el)) continue;
        const txt = compact(el.innerText || el.textContent || '', 400);
        if (!txt) continue;
        const cells = Array.from(el.querySelectorAll('td,th,[role=gridcell],[role=cell],.ag-cell'))
          .map(c => compact(c.innerText || c.textContent || '', 160))
          .filter(Boolean);
        const key = el.getAttribute?.('data-row-id')
          || el.getAttribute?.('row-id')
          || el.getAttribute?.('row-index')
          || el.getAttribute?.('aria-rowindex')
          || el.getAttribute?.('data-index')
          || txt;
        if (!seen.has(key)) {
          seen.set(key, cells.length ? { key, cells, text: txt } : { key, text: txt });
          added++;
        }
      }
      return added;
    };

    // Virtualizers may coalesce two scrolls if the second arrives before the
    // first render. Only wait on the slow path, while we still see old rows.
    const waitForRows = (timeout = 350) => new Promise((resolve, reject) => {
      let scanTimer;
      const stop = () => {
        observer.disconnect();
        clearTimeout(deadline);
        clearTimeout(scanTimer);
      };
      const scan = final => {
        if (!final) scanTimer = undefined;
        try {
          const added = harvest();
          if (added || final) { stop(); resolve(added); }
        } catch (error) {
          stop();
          reject(error);
        }
      };
      const observer = new MutationObserver(() => {
        if (!scanTimer) scanTimer = setTimeout(() => scan(false), 12);
      });
      observer.observe(searchRoot, { childList: true, subtree: true, characterData: true, attributes: true });
      const deadline = setTimeout(() => scan(true), timeout);
    });

    harvest();
    let scrollsDone = 0;
    let emptyStreak = 0;
    // Spend the existing 1s collection-wide grace on the actual missing
    // viewport, not on extra scrolls which may cancel its pending render.
    let latePaintMsLeft = 1000;
    // A short DOM alone does not establish virtual scrolling (static lists may
    // have gaps or footers). Require a successful scroll to add keys while
    // previously collected keys are no longer among the current DOM rows.
    let replacedWindow = false;
    const rowsEndAboveViewport = () => {
      if (!replacedWindow) return false;
      let edge = isDoc ? innerHeight
        : container.getBoundingClientRect?.().top + (container.clientTop || 0) + container.clientHeight;
      if (!Number.isFinite(edge)) return false;
      let bottom = -Infinity;
      let parent;
      let sameParent = true;
      for (const el of resolveRows()) {
        const rect = el.getBoundingClientRect?.();
        if (!rect || !rect.height) continue;
        if (parent === undefined) parent = el.parentElement || null;
        else if (parent !== el.parentElement) sameParent = false;
        bottom = Math.max(bottom, rect.bottom);
        if (bottom >= edge - 2) return false;
      }
      // In a spacer-backed list, trailing content outside the row band is
      // not a missing virtual row. The band's physical end is authoritative.
      const band = sameParent && parent?.getBoundingClientRect?.();
      if (band && band.height > 0 && Number.isFinite(band.bottom)) {
        edge = Math.min(edge, band.bottom);
      }
      return Number.isFinite(bottom) && bottom < edge - 2;
    };
    let lastHarvestTop = isDoc ? scrollY : container.scrollTop;
    let reachedEnd = false;
    for (; scrollsDone < maxScrolls && seen.size < maxItems; scrollsDone++) {
      const before = isDoc ? scrollY : container.scrollTop;
      const maxY = isDoc
        ? Math.max(0, (document.scrollingElement?.scrollHeight || innerHeight) - innerHeight)
        : Math.max(0, container.scrollHeight - container.clientHeight);
      if (before >= maxY - 2 && maxY > 0) { reachedEnd = true; break; }
      // A timed-out render may be replaced by the next scroll. Keep the
      // retry within one viewport of the last rows we actually collected.
      let step = scrollStep;
      if (emptyStreak) {
        const height = isDoc ? innerHeight : container.clientHeight;
        const remaining = height - Math.abs(before - lastHarvestTop);
        step = Math.min(step, Math.max(2, Math.floor(remaining) - 1));
      }
      if (isDoc) window.scrollBy({ top: step, behavior: 'instant' });
      else container.scrollBy({ top: step, behavior: 'instant' });
      await nextFrame();
      let added = harvest();
      const after = isDoc ? scrollY : container.scrollTop;
      const moved = Math.abs(after - before) >= 2;
      if (added === 0 && moved) {
        added = await waitForRows();
        if (!added) {
          const behind = rowsEndAboveViewport();
          if (latePaintMsLeft > 0 && (behind || emptyStreak)) {
            const grace = Math.min(latePaintMsLeft, behind ? 1000 : 250);
            const start = Date.now();
            added = await waitForRows(grace);
            latePaintMsLeft -= added && behind ? Math.min(grace, Math.max(1, Date.now() - start)) : grace;
          }
          // The physical bottom isn't a completed read if the virtualizer has
          // not filled this visible window. Return partial, never false success.
          if (!added && after >= maxY - 2 && rowsEndAboveViewport()) break;
        }
      }
      if (added === 0) {
        emptyStreak++;
        if (!moved) { reachedEnd = true; break; }
        if (emptyStreak >= 2) break;
      } else {
        if (moved && seen.size > renderedRowCount) replacedWindow = true;
        emptyStreak = 0;
        lastHarvestTop = after;
      }
    }
    return {
      items: Array.from(seen.values()),
      totalCollected: seen.size,
      scrollsDone,
      scrolls: scrollsDone,
      reachedEnd,
    };
  }

  async function evalCode(code, timeoutMs = 0) {
    keepAlive();
    try {
      const dispatchBuiltin = (src) => {
        if (typeof src !== 'string' || !src.endsWith(')')) return { hit: false };
        const pInspect = '__novaBrowser.inspectPreDismiss(';
        if (src.startsWith(pInspect)) {
          let arg;
          try { arg = JSON.parse(src.slice(pInspect.length, -1)); } catch { return { hit: false }; }
          return { hit: true, out: inspectPreDismiss(arg) };
        }
        const pSettle = '__novaBrowser.waitPreDismissSettle(';
        if (src.startsWith(pSettle)) {
          let args;
          try { args = JSON.parse(`[${src.slice(pSettle.length, -1)}]`); } catch { return { hit: false }; }
          return { hit: true, out: waitPreDismissSettle(args[0], args[1], args[2], args[3], args[4]) };
        }
        return { hit: false };
      };
      const run = Promise.resolve().then(() => {
        const direct = dispatchBuiltin(code);
        return direct.hit ? direct.out : (0, eval)(code);
      });
      const value = timeoutMs > 0
        ? await Promise.race([
            run,
            new Promise((_, reject) => setTimeout(() => reject(Error(`脚本执行超过 ${Math.round(timeoutMs / 1000)} 秒超时`)), timeoutMs)),
          ])
        : await run;
      const encoded = JSON.stringify(value ?? null);
      if (encoded === undefined) return { ok: true, value: null, jsonBytes: 4 };
      // Allow up to 4 MiB in-page; Rust engine.rs auto-spills > 64KB payloads to a temp JSON file.
      if (encoded.length > 4 * 1024 * 1024) return { ok: false, error: '脚本返回值超过 4MB 上限，请分页或精简返回 JSON' };
      return { ok: true, value: JSON.parse(encoded), jsonBytes: encoded.length };
    } catch (err) {
      return { ok: false, error: String(err?.stack || err).slice(0, 3000) };
    }
  }

  const api = {
    v: 10,
    h: RUNTIME_HASH,
    observe,
    resolve,
    locateTarget,
    selectOption,
    setDateLikeValue,
    readEditableValue,
    verifyTyped,
    findFileInput,
    quickState,
    focusEditableTarget,
    waitEditableFocus,
    fallbackSetInputValue,
    clearFocusedInput(id) {
      if (!hasInputFocus(id)) return false;
      ensureCleared();
      return hasInputFocus(id);
    },
    ensureCleared,
    focused: focusedInfo,
    overlayState,
    inspectPreDismiss,
    waitPreDismissSettle,
    scrollTarget,
    verifyOrFallbackScroll,
    checkExpect,
    isHtml5Draggable,
    html5DragDrop,
    collectList,
    beginActionEpoch,
    awaitActionSettle,
    waitUntilInPage,
    waitQuiet,
    drainCopiedText,
    evalCode,
    cursor: {
      show: showCursor,
      moveTo,
      click: clickFx,
      drag: dragFx,
      glideDrag,
      badge: showBadge,
      dismiss: dismissCursor,
      keepAlive,
      setShotHidden,
      markInput: keepAlive,
      settleForShot: keepAlive,
      pos: () => (hasPos ? [Math.round(cx), Math.round(cy)] : null),
      sync: (x, y) => { if (Number.isFinite(x) && Number.isFinite(y)) { cx = x; cy = y; hasPos = true; } },
    },
  };
  Object.defineProperty(globalThis, '__novaBrowser', { value: api, configurable: true });
})();
