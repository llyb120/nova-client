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

  // -------------------- Persistent-During-Task Virtual Mouse Cursor (Top Frame Only) --------------------
  // Never vanishes during model thinking or waits; only unmounts cleanly when the task ends
  // (dismiss() called via turn-end / abort / detach) or after a 3-minute crash-orphan safety net.
  const ORPHAN_TTL_MS = 180000;
  let host = null, shadow = null, layerEl = null, ptrEl = null, ptrBodyEl = null, rippleEl = null, badgeEl = null;
  let cx = Math.round((window.innerWidth || 1280) * 0.5);
  let cy = Math.round((window.innerHeight || 800) * 0.5);
  let hasPos = false;
  let orphanTimer = 0, unmountTimer = 0, badgeTimer = 0, pressTimer = 0;

  function destroyHostNow() {
    clearTimeout(orphanTimer); orphanTimer = 0;
    clearTimeout(unmountTimer); unmountTimer = 0;
    clearTimeout(badgeTimer); badgeTimer = 0;
    clearTimeout(pressTimer); pressTimer = 0;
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
              opacity:0;transform:translate3d(-999px,-999px,0) scale(.2)}
      @keyframes nova-tap{
        0%{opacity:.95;transform:var(--pos) scale(.22)}
        100%{opacity:0;transform:var(--pos) scale(1.42)}
      }
      .ripple.pop{animation:nova-tap 310ms cubic-bezier(.16,1,.3,1) forwards}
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
             box-shadow:0 4px 12px rgba(2,6,23,.32);opacity:0;transition:opacity 160ms ease}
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

  function placeCursor(x, y, tiltDeg = 0) {
    cx = x; cy = y; hasPos = true;
    if (!ensureCursor()) return;
    ptrEl.classList.add('on');
    ptrEl.style.transform = `translate3d(${x.toFixed(1)}px,${y.toFixed(1)}px,0)`;
    if (ptrBodyEl && !ptrEl.classList.contains('press')) {
      ptrBodyEl.style.transform = Math.abs(tiltDeg) > 0.08 ? `rotate(${tiltDeg.toFixed(2)}deg)` : '';
    }
    badgeEl.style.transform = `translate3d(${x.toFixed(1)}px,${y.toFixed(1)}px,0)`;
  }

  function showBadge(text, ttl = 520) {
    if (!text) { badgeEl?.classList.remove('on'); return; }
    if (!ensureCursor()) return;
    clearTimeout(badgeTimer);
    badgeEl.textContent = text;
    badgeEl.style.transform = `translate3d(${cx.toFixed(1)}px,${cy.toFixed(1)}px,0)`;
    badgeEl.classList.add('on');
    if (ttl > 0) badgeTimer = setTimeout(() => badgeEl?.classList.remove('on'), ttl);
  }

  const nextFrame = () => new Promise(resolve => {
    let done = false;
    const finish = () => { if (!done) { done = true; clearTimeout(t); resolve(); } };
    const t = setTimeout(finish, 22);
    requestAnimationFrame(finish);
  });

  const pause = ms => new Promise(r => setTimeout(r, ms));

  async function moveTo(tx, ty, durationHintMs) {
    tx = clamp(Number(tx) || 0, 0, Math.max(1, innerWidth - 1));
    ty = clamp(Number(ty) || 0, 0, Math.max(1, innerHeight - 1));
    if (!ensureCursor()) { cx = tx; cy = ty; hasPos = true; return [tx, ty]; }
    showBadge('', 0);

    const sx = hasPos ? cx : clamp(tx + (Math.random() < 0.5 ? -1 : 1) * (90 + Math.random() * 80), 24, Math.max(24, innerWidth - 24));
    const sy = hasPos ? cy : clamp(ty + (65 + Math.random() * 75), 24, Math.max(24, innerHeight - 24));
    const dx = tx - sx, dy = ty - sy;
    const dist = Math.hypot(dx, dy);

    if (document.hidden || dist < 3 || durationHintMs === 0) {
      placeCursor(tx, ty, 0);
      return [tx, ty];
    }

    const fitts = 65 + 42 * Math.log2(1 + dist / 28) + (Math.random() * 14 - 7);
    const crispStep = durationHintMs > 0 && durationHintMs <= 60;
    const fastBatch = durationHintMs > 60 && durationHintMs <= 100;
    const dur = crispStep
      ? clamp(Math.round(durationHintMs), 18, 60)
      : (fastBatch
        ? clamp(Math.round(fitts * 0.68), 45, 115)
        : clamp(Math.round(fitts), 65, 195));

    const ux = dx / dist, uy = dy / dist;
    const nx = -uy, ny = ux;
    const side = Math.random() < 0.5 ? 1 : -1;
    const arc1 = side * clamp(dist * (0.035 + Math.random() * 0.08), 3, 38);
    const arc2 = side * clamp(dist * (Math.random() * 0.06 - 0.018), -16, 24);
    const f1 = 0.27 + Math.random() * 0.1;
    const f2 = 0.65 + Math.random() * 0.1;

    const p1x = clamp(sx + dx * f1 + nx * arc1, 4, Math.max(4, innerWidth - 4));
    const p1y = clamp(sy + dy * f1 + ny * arc1, 4, Math.max(4, innerHeight - 4));
    const p2x = clamp(sx + dx * f2 + nx * arc2, 4, Math.max(4, innerWidth - 4));
    const p2y = clamp(sy + dy * f2 + ny * arc2, 4, Math.max(4, innerHeight - 4));

    const driftPhase = Math.random() * Math.PI * 2;
    const driftAmp = clamp(dist * 0.0035, 0, 1.3);

    let prevX = sx, tilt = 0;
    const start = performance.now();
    for (;;) {
      const p = clamp((performance.now() - start) / dur, 0, 1);
      const w = Math.pow(p, 0.85);
      const t = w * w * w * (10 + w * (-15 + 6 * w));
      const inv = 1 - t;
      const bx = inv * inv * inv * sx + 3 * inv * inv * t * p1x + 3 * inv * t * t * p2x + t * t * t * tx;
      const by = inv * inv * inv * sy + 3 * inv * inv * t * p1y + 3 * inv * t * t * p2y + t * t * t * ty;
      const drift = Math.sin(p * Math.PI * 2.4 + driftPhase) * driftAmp * (1 - p) * p * 3.2;
      const x = bx + nx * drift;
      const y = by + ny * drift;
      const vx = x - prevX;
      prevX = x;
      const targetTilt = p > 0.92 ? 0 : clamp(vx * 0.38, -5.5, 5.5);
      tilt = tilt * 0.72 + targetTilt * 0.28;
      placeCursor(x, y, tilt);
      if (p >= 1) break;
      await nextFrame();
    }
    placeCursor(tx, ty, 0);
    if (!fastBatch) await pause(8);
    return [tx, ty];
  }

  function clickFx(x, y) {
    placeCursor(x, y, 0);
    if (!ensureCursor()) return;
    clearTimeout(pressTimer);
    ptrEl.classList.add('press');
    pressTimer = setTimeout(() => {
      ptrEl?.classList.remove('press');
      if (ptrBodyEl) ptrBodyEl.style.transform = '';
    }, 105);
    rippleEl.style.setProperty('--pos', `translate3d(${x.toFixed(1)}px,${y.toFixed(1)}px,0)`);
    rippleEl.classList.remove('pop');
    void rippleEl.offsetWidth;
    rippleEl.classList.add('pop');
  }

  let dragAnimGen = 0;
  function dragFx(phase, x, y) {
    dragAnimGen++;
    placeCursor(x, y, 0);
    if (!ensureCursor()) return;
    if (phase === 'start') {
      ptrEl.classList.add('press');
    } else if (phase === 'end') {
      ptrEl.classList.remove('press');
      if (ptrBodyEl) ptrBodyEl.style.transform = '';
    }
  }

  function glideDrag(x1, y1, x2, y2, durMs = 240) {
    const gen = ++dragAnimGen;
    placeCursor(x1, y1, 0);
    if (!ensureCursor()) return;
    ptrEl.classList.add('press');
    if (document.hidden || durMs <= 0) {
      placeCursor(x2, y2, 0);
      return;
    }
    const dur = clamp(Number(durMs) || 240, 60, 1500);
    const start = performance.now();
    const tick = () => {
      if (gen !== dragAnimGen || !host?.isConnected) return;
      const p = clamp((performance.now() - start) / dur, 0, 1);
      const ease = p * p * (3 - 2 * p);
      placeCursor(x1 + (x2 - x1) * ease, y1 + (y2 - y1) * ease, 0);
      if (p < 1) requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  }

  // -------------------- DOM Helpers & Occlusion-Aware Indexer --------------------
  const nodes = new Map();
  let nextId = 0;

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

  function isRichEditor(el) {
    if (!el || el.nodeType !== 1) return false;
    return Boolean(el.matches?.(RICH_EDITOR_SELECTOR) || el.closest?.(RICH_EDITOR_SELECTOR));
  }

  function isEditable(el) {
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
    const role = el.getAttribute('role');
    return role === 'textbox' || role === 'searchbox' || role === 'combobox';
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

  const GENERIC_ICON_RE = /^(close|x|×|✕|✖|clear|remove|delete|del|cancel|icon|more|info|help|arrow|down|up|chevron|dropdown|toggle|edit|search|reset|sort|关闭|删除|移除|清除|清空|取消|更多|详情|帮助|展开|收起|排序|搜索|编辑|重置)?$/i;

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
      || el.querySelector?.('svg title')?.textContent || '';
    if (alt.trim()) return compact(alt, 100);
    const hint = el.getAttribute('data-testid') || el.getAttribute('data-icon') || el.getAttribute('name') || '';
    return compact(hint, 60);
  }

  function elementName(el, rect) {
    const base = rawElementName(el);
    const r = rect || el.getBoundingClientRect();
    if (r.width <= 42 && r.height <= 42 && GENERIC_ICON_RE.test(base)) {
      let p = el.parentElement;
      for (let depth = 0; depth < 2 && p && p !== document.body; depth++, p = p.parentElement) {
        const pr = p.getBoundingClientRect();
        if (pr.width > 360 || pr.height > 58) break;
        const inp = p.querySelector('input:not([type=hidden]):not([type=checkbox]):not([type=radio]),textarea');
        if (inp && inp !== el) {
          const inpHint = compact(inp.getAttribute('placeholder') || inp.getAttribute('aria-label') || inp.value || 'input', 36);
          return `${base || 'clear'} (in input: ${inpHint})`;
        }
        const pt = compact(p.innerText || p.textContent || '', 44);
        if (pt && pt.toLowerCase() !== base.toLowerCase() && pt.length <= 40) {
          return `${base || 'icon'} (in: ${pt})`;
        }
      }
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
    '[role=dialog]', '[role=alertdialog]', '[role=listbox]', '[role=menu]', '[role=tree]',
    '[role=tooltip]', '[data-state=open]', '.ant-popover:not(.ant-popover-hidden)',
    '.el-popper[aria-hidden=false]', 'dialog[open]', '[aria-modal=true]',
  ].join(',');

  const CONFIRM_RE = /\b(confirm|apply|ok|okay|save|done|submit)\b|确定|确认|应用|保存|完成|提交/i;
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

  function collectRoots(metaOut = null) {
    const out = [document];
    const filter = makeElementFilter(null);
    const deadline = performance.now() + 15;
    let customCount = 0;
    let opaqueCount = 0;
    for (let i = 0; i < out.length && out.length < 128; i++) {
      const walker = document.createTreeWalker(out[i], NodeFilter.SHOW_ELEMENT, filter);
      let n, budget = 0;
      while ((n = walker.nextNode()) && ++budget < 4000) {
        if ((budget & 255) === 0 && performance.now() > deadline) break;
        if (n.shadowRoot && !n.hasAttribute?.('data-nova-ignore')) {
          out.push(n.shadowRoot);
        } else if (n.tagName?.includes('-') && !n.shadowRoot) {
          customCount++;
        } else if (!n.shadowRoot && n.childElementCount === 0 && /^(DIV|SECTION|ARTICLE|MAIN|ASIDE)$/.test(n.tagName)) {
          // Standard HTML elements can host Closed Shadow DOM (empty light children yet non-trivial box).
          if (!(n.textContent || '').trim()) {
            const r = n.getBoundingClientRect?.();
            if (r && r.width >= 160 && r.height >= 64) opaqueCount++;
          }
        }
      }
    }
    if (metaOut) {
      metaOut.hasCustomElements = customCount > 0;
      metaOut.hasOpaqueContainers = opaqueCount > 0;
    }
    return out;
  }

  function createVisHelper(vw, vh) {
    const styleCache = new WeakMap();
    const rectCache = new WeakMap();
    const ancCache = new WeakMap();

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
          || parseFloat(st.opacity) <= 0.01 || el.inert || isHiddenClipPath(st)) {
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

    const visibleRect = (el, scope) => {
      const st = styleOf(el);
      if (st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse' || el.inert) return null;
      const checkable = el.tagName === 'INPUT' && (el.type === 'checkbox' || el.type === 'radio');
      const isDisabledSemantic = Boolean(el.disabled || el.matches?.(':disabled') || el.getAttribute?.('aria-disabled') === 'true')
        && (el.tagName === 'BUTTON' || el.tagName === 'INPUT' || el.getAttribute?.('role') === 'button');
      const r = rectOf(el);
      const visuallyHiddenCheckable = checkable && (
        r.width < 2 || r.height < 2 || parseFloat(st.opacity) <= 0.01 || isHiddenClipPath(st)
        || (r.width <= 2 && r.height <= 2)
      );
      if (visuallyHiddenCheckable) {
        const assocLabel = el.closest('label') || el.labels?.[0] || null;
        if (assocLabel && assocLabel !== el) {
          const lst = styleOf(assocLabel);
          if (lst.display !== 'none' && lst.visibility !== 'hidden' && lst.visibility !== 'collapse' && !assocLabel.inert) {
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
      if (parseFloat(st.opacity) <= 0.01 && !checkable) return null;
      if (st.pointerEvents === 'none' && !checkable && !isDisabledSemantic) return null;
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
      for (let n = hit; n && n !== el; n = parentOf(n)) {
        if (n.matches?.(NESTED_CONTROL) && !(el.tagName === 'LABEL' && n === el.control)) {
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
      const rawRects = Array.from(rectSource.getClientRects()).filter(q => q.width >= 2 && q.height >= 2);
      const srcRect = rectOf(rectSource);
      const list = rawRects.length
        ? rawRects.sort((a, b) => b.width * b.height - a.width * a.height)
        : (srcRect.width >= 2 && srcRect.height >= 2 ? [srcRect] : []);
      const probes = fast
        ? [[0.5, 0.5], [0.22, 0.5], [0.78, 0.5], [0.5, 0.25], [0.5, 0.75]]
        : [[0.5, 0.5], [0.25, 0.5], [0.75, 0.5], [0.5, 0.25], [0.5, 0.75], [0.15, 0.5], [0.85, 0.5], [0.25, 0.25], [0.75, 0.75]];
      const maxRects = fast ? 3 : 6;
      const lblFallback = checkable
        ? (assocLabel || (el.parentElement && rectOf(el.parentElement).height <= 64 ? el.parentElement : null))
        : null;

      for (const q of list.slice(0, maxRects)) {
        const l = Math.max(clip[0], q.left);
        const t = Math.max(clip[1], q.top);
        const ri = Math.min(clip[2], q.right);
        const b = Math.min(clip[3], q.bottom);
        const w = ri - l, h = b - t;
        if (w < 2 || h < 2) continue;
        const pts = w > 18 ? probes : [[0.5, 0.5]];
        for (const [u, v] of pts) {
          const px = l + w * u, py = t + h * v;
          const hit = hitDeep(px, py);
          if (!hit) {
            if (document.hidden) return { x: px, y: py };
            continue;
          }
          if (hit === el) return { x: px, y: py };
          if (containsDeep(el, hit)) {
            if (!isNestedControlHit(el, hit)) return { x: px, y: py };
            continue;
          }
          if (lblFallback && containsDeep(lblFallback, hit)) return { x: px, y: py };
          if (isDisabledSemantic && fast && containsDeep(hit, el)) return { x: px, y: py };
        }
      }
      return null;
    };

    return { styleOf, rectOf, ancestorClip, visibleRect, findClickablePoint };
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

  function detectOverlay(allRoots, vis, vw, vh, floatingCandidates = []) {
    const candidates = [];
    const seen = new Set();

    const tryAdd = (el, semantic) => {
      if (!el || isIgnored(el) || seen.has(el) || el === document.body || el === document.documentElement) return;
      seen.add(el);
      const tag = el.tagName;
      if (tag === 'HEADER' || tag === 'NAV' || tag === 'ASIDE' || tag === 'FOOTER' || tag === 'MAIN') return;
      const roleLow = (el.getAttribute('role') || '').toLowerCase();
      if (!semantic && (roleLow === 'complementary' || roleLow === 'region' || roleLow === 'status' || roleLow === 'banner' || roleLow === 'navigation')) return;
      const vr = vis.visibleRect(el, 'viewport');
      if (!vr) return;
      const [l, t, ri, b] = vr;
      const w = ri - l, h = b - t;
      if (w < 110 || h < 64) return;
      if (w * h > vw * vh * 0.92 && !semantic) return;
      const st = vis.styleOf(el);
      const pos = st.position;
      const zNum = effectiveZ(el, vis.styleOf);
      if (!semantic) {
        if (pos !== 'fixed' && pos !== 'absolute') return;
        // Skip fixed full-height sidebars, full-width top/bottom bars, and narrow floating icon toolbars
        if ((h > vh * 0.82 && (l <= 2 || ri >= vw - 2)) || (w > vw * 0.85 && (t <= 2 || b >= vh - 2))) return;
        if (w <= 76 || h <= 76) return;
        // Skip persistent corner-docked chat/support/cookie/assistant floating widgets
        const widgetHint = `${el.id || ''} ${el.getAttribute('aria-label') || ''} ${el.getAttribute('title') || ''} ${typeof el.className === 'string' ? el.className : ''}`;
        if (pos === 'fixed' && PERSISTENT_WIDGET_RE.test(widgetHint)) return;
        if (pos === 'fixed' && b >= vh - 36 && (ri >= vw - 36 || l <= 36) && w <= 380 && h <= 160) return;
        const hasShadow = Boolean(st.boxShadow && st.boxShadow !== 'none');
        const hasBg = Boolean(st.backgroundColor && st.backgroundColor !== 'rgba(0, 0, 0, 0)' && st.backgroundColor !== 'transparent');
        const hasBorder = parseFloat(st.borderTopWidth) > 0 || parseFloat(st.borderBottomWidth) > 0;
        if (!hasShadow && !(hasBg && hasBorder)) return;
        if (zNum < 5 && !hasShadow && el.parentElement !== document.body) return;
      }
      // Must actually be topmost at a probe point inside itself
      const probes = [[0.5, 0.5], [0.25, 0.25], [0.75, 0.25], [0.5, 0.75]];
      const onTop = probes.some(([u, v]) => {
        const hit = hitDeep(l + w * u, t + h * v);
        return hit && containsDeep(el, hit);
      });
      if (!onTop) return;
      const isTooltip = roleLow === 'tooltip';
      if (!isTooltip && !el.querySelector('input,button,select,textarea,a[href],[role=option],[role=checkbox],[role=radio],[role=menuitem],[role=button],[tabindex]')) {
        return;
      }
      if (isTooltip && !(el.innerText || el.textContent || '').trim()) return;
      candidates.push({ el, rect: [Math.round(l), Math.round(t), Math.round(w), Math.round(h)], z: zNum, semantic, area: w * h });
    };

    for (const root of allRoots) {
      for (const el of root.querySelectorAll(OVERLAY_SELECTOR)) tryAdd(el, true);
    }
    for (const el of floatingCandidates) tryAdd(el, false);

    if (!candidates.length) return null;

    // Keep tightest floating overlay root (drop outer full-screen wrappers containing a smaller panel)
    const pruned = candidates.filter(c => !candidates.some(o => o !== c && containsDeep(c.el, o.el) && o.area < c.area * 0.85));
    // Also drop inner child sections that sit strictly inside a parent overlay panel of similar z
    const roots = pruned.filter(c => !pruned.some(o => o !== c && containsDeep(o.el, c.el) && o.z >= c.z));
    const list = roots.length ? roots : pruned;
    list.sort((a, b) => (b.z - a.z) || (Number(b.semantic) - Number(a.semantic)) || (b.area - a.area));
    const top = list[0];
    if (!top) return null;

    const roleAttr = (top.el.getAttribute('role') || '').toLowerCase();
    const kind = (roleAttr === 'dialog' || roleAttr === 'alertdialog' || top.el.tagName === 'DIALOG' || top.el.getAttribute('aria-modal') === 'true')
      ? 'dialog'
      : (roleAttr === 'menu' || roleAttr === 'listbox' ? 'menu' : (roleAttr === 'tooltip' ? 'tooltip' : 'popover'));

    let hasConfirm = false;
    for (const btn of top.el.querySelectorAll('button,[role=button],input[type=submit],input[type=button]')) {
      if (btn.disabled || btn.getAttribute('aria-disabled') === 'true') continue;
      if (!vis.visibleRect(btn, 'viewport')) continue;
      if (CONFIRM_RE.test(rawElementName(btn))) { hasConfirm = true; break; }
    }

    const outsidePoint = findOutsidePoint(top.el, top.rect, vw, vh);
    return { el: top.el, kind, rect: top.rect, hasConfirm, outsidePoint };
  }

  function isNeutralBlankTarget(el) {
    if (!el || isIgnored(el)) return false;
    if (el.closest?.(INTERACTIVE_ANCESTOR)) return false;
    const tag = el.tagName;
    if (tag === 'CANVAS' || tag === 'IMG' || tag === 'VIDEO' || tag === 'IFRAME' || tag === 'SVG' || tag === 'PATH') return false;
    if (el.isContentEditable) return false;
    const st = getComputedStyle(el);
    if (st.cursor === 'pointer' || st.cursor === 'text') return false;
    return true;
  }

  function findOutsidePoint(overlayEl, rect, vw = innerWidth || 1, vh = innerHeight || 1) {
    const [ol, ot, ow, oh] = rect || [0, 0, 0, 0];
    const or = ol + ow, ob = ot + oh;
    const pad = 28;
    const pts = overlayEl ? [
      [ol - pad, ot + Math.min(40, oh * 0.25)],
      [ol - pad, ot + oh * 0.5],
      [ol - pad, Math.max(24, ot - pad)],
      [or + pad, ot + Math.min(40, oh * 0.25)],
      [ol + ow * 0.5, ot - pad],
      [ol + ow * 0.5, ob + pad],
    ] : [];
    for (let gy = 0.08; gy <= 0.92; gy += 0.14) {
      for (let gx = 0.06; gx <= 0.94; gx += 0.12) {
        pts.push([vw * gx, vh * gy]);
      }
    }

    let best = null;
    for (const [rx, ry] of pts) {
      const x = Math.round(rx), y = Math.round(ry);
      if (x < 12 || y < 12 || x > vw - 12 || y > vh - 12) continue;
      if (overlayEl && x >= ol - 6 && x <= or + 6 && y >= ot - 6 && y <= ob + 6) continue;
      const hit = hitDeep(x, y);
      if (!hit || (overlayEl && containsDeep(overlayEl, hit))) continue;

      if (overlayEl) {
        const hst = getComputedStyle(hit);
        const hr = hit.getBoundingClientRect();
        const isBackdrop = hit !== document.body && hit !== document.documentElement
          && hst.position === 'fixed' && hr.width > vw * 0.7 && hr.height > vh * 0.7
          && !(hit.innerText || '').trim();
        if (isBackdrop) return [x, y];
      }

      if (!isNeutralBlankTarget(hit)) continue;
      const safeMargin = [[14, 0], [-14, 0], [0, 14], [0, -14]].every(([dx, dy]) => {
        const nh = hitDeep(x + dx, y + dy);
        return nh && (!overlayEl || !containsDeep(overlayEl, nh)) && isNeutralBlankTarget(nh);
      });
      const dist = overlayEl ? Math.hypot(x - (ol + ow * 0.5), y - (ot + oh * 0.5)) : Math.hypot(x - vw * 0.5, y - vh * 0.2);
      const score = (safeMargin ? 60 : 20)
        + (/^(BODY|HTML|MAIN|SECTION|DIV|HEADER|H1|H2|H3)$/.test(hit.tagName) ? 20 : 0)
        - dist * 0.03;
      if (!best || score > best.score) best = { x, y, score };
      if (best.score >= 74) return [best.x, best.y];
    }
    return best ? [best.x, best.y] : null;
  }

  function scanFloatingCandidates(allRoots, vis, vw, vh) {
    const out = [];
    const filter = makeElementFilter(vis);
    for (const root of allRoots) {
      let scanned = 0;
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, filter);
      for (let el; (el = walker.nextNode()) && scanned < 2400;) {
        const tag = el.tagName;
        if (tag === 'SPAN' || tag === 'A' || tag === 'P' || tag === 'IMG' || tag === 'INPUT' || tag === 'BUTTON' || tag === 'SVG') continue;
        const r = el.getBoundingClientRect();
        if (r.width < 110 || r.height < 64 || r.bottom <= 0 || r.top >= vh || r.right <= 0 || r.left >= vw) continue;
        scanned++;
        const st = vis.styleOf(el);
        if (st.position === 'fixed' || st.position === 'absolute') {
          out.push(el);
        }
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
      return { open: false, safeBlankPoint: findOutsidePoint(null, null, vw, vh) };
    }
    return { open: true, kind: ov.kind, rect: ov.rect, hasConfirm: ov.hasConfirm, outsidePoint: ov.outsidePoint };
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
    let best = null;
    for (const { el, rect } of scrollables) {
      const [l, t, ri, b] = rect;
      const w = ri - l, h = b - t;
      const maxY = el.scrollHeight - el.clientHeight;
      if (maxY <= 32) continue;
      if (w < vw * 0.35 || h < vh * 0.35) continue;
      const score = w * h + (el.tagName === 'MAIN' ? vw * vh * 0.5 : 0);
      if (!best || score > best.score) best = { el, rect, isDocument: false, score };
    }
    if (best) return best;
    return { el: se, rect: [0, 0, vw, vh], isDocument: true };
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
      el = axis === 'x' ? null : (primaryScrollerRef?.deref() || null);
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
  function detectAuthGate(allRoots, vis) {
    const CAPTCHA_HOST_RE = /challenges\.cloudflare\.com|turnstile|recaptcha|hcaptcha|geetest|arkoselabs|funcaptcha|captcha/i;
    const CAPTCHA_TXT_RE = /verify you are human|i'?m not a robot|人机验证|安全验证|拖动滑块|完成验证|请点击图中/i;
    const MFA_TXT_RE = /two-factor|2fa|authenticator|verification code|one-time code|扫码登录|微信扫码|短信验证码|双重验证|二次验证/i;
    for (const root of allRoots) {
      for (const fr of root.querySelectorAll('iframe')) {
        const src = `${fr.getAttribute('src') || ''} ${fr.getAttribute('title') || ''}`;
        if (CAPTCHA_HOST_RE.test(src) && vis.visibleRect(fr, 'viewport')) {
          return { kind: 'captcha', reason: `检测到人机校验组件 (${compact(src, 80)})` };
        }
      }
      for (const el of root.querySelectorAll('[class*="captcha" i],[id*="captcha" i],[class*="turnstile" i],[data-sitekey]')) {
        if (vis.visibleRect(el, 'viewport')) {
          return { kind: 'captcha', reason: '页面存在可见人机验证/验证码组件，需人工完成验证' };
        }
      }
    }
    const bodyText = compact((document.body?.innerText || '').slice(0, 1500), 600);
    if (CAPTCHA_TXT_RE.test(bodyText)) {
      return { kind: 'captcha', reason: '页面提示需完成人机安全验证，请交由用户处理' };
    }
    const hasOtpInput = Boolean(document.querySelector('input[autocomplete="one-time-code"],input[name*="otp" i],input[name*="totp" i],input[name*="mfa" i]'));
    if (hasOtpInput || (MFA_TXT_RE.test(bodyText) && !document.querySelector('article,table,[role=grid]'))) {
      return { kind: 'mfa', reason: '页面需要扫码/短信/二次验证（MFA），建议交由用户完成' };
    }
    const pathLow = (location.pathname + location.search).toLowerCase();
    const hasPwd = Array.from(document.querySelectorAll('input[type="password"]')).some(el => vis.visibleRect(el, 'viewport'));
    if (hasPwd && /(login|signin|sign-in|sso|oauth|auth|passport|account)/i.test(pathLow)) {
      return { kind: 'login', reason: '页面已跳转至登录页（检测到密码输入框），如需复用真实 Chrome 登录态请切换或人工登录' };
    }
    return null;
  }

  function detectLoadingHint(allRoots, vis) {
    let busyCount = 0;
    let spinnerCount = 0;
    for (const root of allRoots) {
      for (const el of root.querySelectorAll('[aria-busy="true"],.ant-spin-spinning,.el-loading-mask:not([style*="display: none"]),[class*="skeleton" i],[class*="loading-spinner" i]')) {
        if (vis.visibleRect(el, 'viewport')) {
          if (el.getAttribute('aria-busy') === 'true') busyCount++;
          else spinnerCount++;
        }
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

  function detectVirtualGrid(allRoots, vis) {
    for (const root of allRoots) {
      for (const g of root.querySelectorAll('[role=grid],[role=treegrid],.ag-root,.ag-body-viewport,[data-tanstack-table]')) {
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

    nodes.clear();
    nextId = Number(opts.idOffset) || 0;
    const rootMeta = { hasCustomElements: false, hasOpaqueContainers: false };
    const allRoots = collectRoots(rootMeta);
    const vis = createVisHelper(vw, vh);

    const seen = new Set();
    const raw = [];
    const floatingCandidates = [];
    const scrollables = [];
    let hasIframes = false;

    const filter = makeElementFilter(vis);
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
      // Single TreeWalker collects: clickable divs/spans/lis/anchors/svgs, scrollable containers, AND floating overlay panels!
      let scanned = 0;
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, filter);
      for (let el; (el = walker.nextNode()) && scanned < 2200;) {
        const tag = el.tagName;
        const vr = vis.visibleRect(el, 'viewport');
        if (!vr) continue;
        const rw = vr[2] - vr[0], rh = vr[3] - vr[1];
        if (rw < 6 || rh < 6) continue;
        scanned++;
        const st = vis.styleOf(el);

        // Collect floating overlay candidates (independent of class names or DOM depth!)
        if ((st.position === 'fixed' || st.position === 'absolute') && rw >= 110 && rh >= 64
            && tag !== 'SPAN' && tag !== 'A' && tag !== 'P' && tag !== 'IMG' && tag !== 'SVG' && tag !== 'INPUT' && tag !== 'BUTTON') {
          floatingCandidates.push(el);
        }

        const isScroll = el !== document.scrollingElement
          && ((el.scrollHeight > el.clientHeight + 8 && /auto|scroll|overlay/.test(st.overflowY))
            || (el.scrollWidth > el.clientWidth + 8 && /auto|scroll|overlay/.test(st.overflowX)));
        if (isScroll) scrollables.push({ el, rect: vr });

        if (seen.has(el)) continue;
        if (tag === 'LABEL') {
          const ctrl = el.control || el.querySelector('input[type=checkbox],input[type=radio]');
          if (ctrl && seen.has(ctrl)) continue;
        }
        const isSmallIcon = rw <= 36 && rh <= 36 && (tag === 'SVG' || tag === 'I' || Boolean(el.querySelector('svg,img')));
        const isPtr = st.cursor === 'pointer' && rw * rh < vw * vh * 0.25
          && !el.querySelector(INTERACTIVE_ANCESTOR)
          && !el.closest(INTERACTIVE_ANCESTOR);
        if (isScroll || (isPtr && (el.childElementCount <= 6 || tag === 'LI' || tag === 'A' || isSmallIcon))) {
          const up = parentOf(el);
          // Allow small clickable SVG/icon buttons even if an ancestor has cursor:pointer, unless parent is also tiny
          if (isPtr && !isScroll && up && up.nodeType === 1 && vis.styleOf(up).cursor === 'pointer' && tag !== 'LI' && tag !== 'A') {
            const ur = vis.rectOf(up);
            if (!isSmallIcon || (ur.width <= 44 && ur.height <= 44)) continue;
          }
          seen.add(el);
          raw.push(el);
        }
      }
    }

    const meaningfulFrame = isTop || (vw >= 240 && vh >= 180);
    const overlay = meaningfulFrame ? detectOverlay(allRoots, vis, vw, vh, floatingCandidates) : null;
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

    const items = [];
    const overlayItemIds = [];
    let primaryScrollItemId = null;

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

      const name = elementName(el, { width: rw, height: rh });
      if ((el.tagName === 'DIV' || el.tagName === 'SPAN') && !name && !isEditable(el) && !isScroll && !el.querySelector('svg,img,canvas')) {
        continue;
      }

      const role = el.getAttribute('role') || (checkable ? el.type : el.tagName.toLowerCase());
      const href = el.tagName === 'A' ? compact(el.getAttribute('href') || '', 140) : '';
      if (query) {
        const hay = `${name} ${role} ${href} ${el.value || ''}`.toLowerCase();
        if (!hay.includes(query)) continue;
      }

      const id = ++nextId;
      nodes.set(id, {
        ref: new WeakRef(el),
        tag: el.tagName,
        role,
        name,
        inRow: Boolean(el.closest?.('[role=row],[role=listitem],[role=gridcell],tr,li')),
      });
      if (primary && !primary.isDocument && el === primary.el) primaryScrollItemId = id;
      const cxp = hitPt ? Math.round(hitPt.x) : Math.round((cl + cr) * 0.5);
      const cyp = hitPt ? Math.round(hitPt.y) : Math.round((ct + cb) * 0.5);
      const isPwd = el.tagName === 'INPUT' && el.type === 'password';
      const val = el.tagName === 'SELECT'
        ? compact(el.options?.[el.selectedIndex]?.text || el.value || '', 80)
        : (el.isContentEditable ? compact(el.innerText, 80)
          : (el.tagName === 'INPUT' && !checkable && el.type !== 'button' && el.type !== 'submit'
            ? (isPwd ? '***' : compact(el.value, 80))
            : (el.tagName === 'TEXTAREA' ? compact(el.value, 80) : '')));
      const checked = checkable ? Boolean(el.checked)
        : (el.getAttribute('aria-checked') === 'true' ? true
          : (el.getAttribute('aria-selected') === 'true' ? true : undefined));
      const expanded = el.getAttribute('aria-expanded');
      const inOverlay = Boolean(overlay && containsDeep(overlay.el, el));
      if (inOverlay) overlayItemIds.push(id);

      const entry = {
        id,
        role,
        name,
        x: cxp,
        y: cyp,
        rect: [Math.round(cl), Math.round(ct), Math.round(Math.max(0, rw)), Math.round(Math.max(0, rh))],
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
      items.push(entry);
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
      hasOpaqueContainers: rootMeta.hasOpaqueContainers,
      items,
      text,
      observeMs: Math.round(performance.now() - started),
    };
    if (isTop) {
      const ag = detectAuthGate(allRoots, vis);
      if (ag) out.authGate = ag;
      const lh = detectLoadingHint(allRoots, vis);
      if (lh) out.loadingHint = lh;
      const pdf = detectPdfInfo();
      if (pdf) out.pdfInfo = pdf;
      const vg = detectVirtualGrid(allRoots, vis);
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
    }
    return out;
  }

  // -------------------- O(1) Target Resolver --------------------
  async function resolve(id, actionKind = '') {
    keepAlive();
    const entry = nodes.get(Number(id));
    const el = entry?.ref?.deref();
    if (!el || !el.isConnected) throw Error(`元素 [${id}] 已消失或页面已变化，请重新查看视图`);
    const st = getComputedStyle(el);
    if (st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse' || el.inert) {
      throw Error(`元素 [${id}] 当前不可见`);
    }
    const isDisabled = Boolean(
      el.disabled
      || el.matches?.(':disabled')
      || el.getAttribute?.('aria-disabled') === 'true'
      || el.closest?.('[aria-disabled="true"]')
    );
    if ((actionKind === 'click' || actionKind === 'type') && isDisabled) {
      throw Error(`元素 [${id}] 当前处于禁用状态（disabled），无法操作`);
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
        throw Error(`元素 [${id}] 类型已变化（原 ${entry.role} -> 现 ${curRole}），请重新查看视图`);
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
          throw Error(`元素 [${id}] 内容已变化（原 "${entry.name.slice(0, 30)}" -> 现 "${curName.slice(0, 30)}"），请重新查看视图`);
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
    }

    let r = el.getBoundingClientRect();
    const assocLabel = checkable ? (el.closest('label') || el.labels?.[0] || null) : null;
    if (!best && checkable && (r.width < 2 || r.height < 2) && assocLabel) {
      r = assocLabel.getBoundingClientRect();
    }
    if (r.width <= 0 || r.height <= 0) throw Error(`元素 [${id}] 当前不可见`);
    const cl = clamp(r.left, 0, vw), ct = clamp(r.top, 0, vh);
    const cr = clamp(r.right, 0, vw), cb = clamp(r.bottom, 0, vh);

    if (!best) {
      const mx = (cl + cr) * 0.5, my = (ct + cb) * 0.5;
      if (actionKind === 'click' || actionKind === 'type') {
        const blocker = hitDeep(mx, my);
        if (blocker && !containsDeep(el, blocker) && !(assocLabel && containsDeep(assocLabel, blocker))) {
          throw Error(`元素 [${id}] 当前被上层弹层或其它元素遮挡，请先用 op="dismiss" 关闭浮层或重新查看视图`);
        }
      }
      best = { x: mx, y: my };
    }
    return {
      x: best.x,
      y: best.y,
      rect: [cl, ct, Math.max(0, cr - cl), Math.max(0, cb - ct)],
      tag: el.tagName.toLowerCase(),
      inputType: el.tagName === 'INPUT' ? (el.type || 'text').toLowerCase() : '',
      role: el.getAttribute('role') || el.tagName.toLowerCase(),
      name: elementName(el, r),
      editable: isEditable(el),
      password: el.tagName === 'INPUT' && el.type === 'password',
      ...(actionKind === 'type' ? { currentValue: readEditableValue(id) } : {}),
    };
  }

  function setDateLikeValue(id, rawText) {
    keepAlive();
    const el = (id !== undefined && id !== null ? nodes.get(Number(id))?.ref?.deref() : null) || activeDeep();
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

  function readEditableValue(id) {
    const active = activeDeep();
    const orig = (id !== undefined && id !== null) ? nodes.get(Number(id))?.ref?.deref() : null;
    let el = orig && orig.isConnected ? orig : active;
    if (el && !isEditable(el)) {
      const inner = el.querySelector?.('input:not([type=hidden]),textarea,[contenteditable]:not([contenteditable=false]),[role=textbox],[role=searchbox]');
      if (inner && isEditable(inner)) el = inner;
      else if (active && isEditable(active)) el = active;
    }
    if (!el || !el.isConnected) return null;
    return el.isContentEditable ? (el.innerText || '') : ('value' in el ? String(el.value ?? '') : null);
  }

  function verifyTyped(id, expectedText, wasCleared, beforeVal) {
    const active = activeDeep();
    const orig = (id !== undefined && id !== null) ? nodes.get(Number(id))?.ref?.deref() : null;
    let el = orig && orig.isConnected ? orig : active;
    if (el && !isEditable(el)) {
      const inner = el.querySelector?.('input:not([type=hidden]),textarea,[contenteditable]:not([contenteditable=false]),[role=textbox],[role=searchbox]');
      if (inner && isEditable(inner)) el = inner;
      else if (active && isEditable(active)) el = active;
    }
    if (!el || !el.isConnected) {
      return { ok: false, focused: false, matched: false, reason: '输入后目标元素已消失或失去焦点' };
    }
    const focused = Boolean(active && (active === el || containsDeep(el, active) || (orig && containsDeep(orig, active))));
    const isPwd = el.tagName === 'INPUT' && el.type === 'password';
    const rawVal = el.isContentEditable ? (el.innerText || '') : ('value' in el ? String(el.value ?? '') : null);
    if (rawVal === null) {
      return { ok: focused, focused, matched: focused, actual: null, reason: focused ? '' : '焦点未落在可编辑元素上' };
    }
    const exp = String(expectedText ?? '');
    const matched = exp.length === 0
      ? (wasCleared ? rawVal.trim().length === 0 : true)
      : (rawVal === exp || rawVal.includes(exp) || rawVal.trim() === exp.trim());
    const hasBefore = typeof beforeVal === 'string';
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
    const isCombobox = el.getAttribute?.('role') === 'combobox' || Boolean(el.getAttribute?.('aria-autocomplete'));
    const chipAutoCleared = isCombobox && focused && rawVal.length === 0 && hasBefore && beforeVal.length === 0;
    // Allow masked/formatted inputs (e.g. phone/currency) as long as focus stayed, value is non-empty,
    // and it did not remain stuck on the exact pre-existing value.
    const ok = matched || richMatched || chipAutoCleared || (focused && exp.length > 0 && rawVal.length > 0 && !unchangedStale);
    return {
      ok,
      focused,
      matched,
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
      const el = nodes.get(Number(id))?.ref?.deref();
      if (!el || !el.isConnected) throw Error(`元素 [${id}] 已消失，请重新查看视图`);
      if (isValidFile(el)) return el;
      if (el.tagName === 'LABEL' && isValidFile(el.control)) return el.control;
      const inside = el.querySelector?.('input[type=file]:not([disabled])');
      if (isValidFile(inside)) return inside;
      let p = el.parentElement;
      for (let d = 0; d < 2 && p && p !== document.body; d++, p = p.parentElement) {
        const near = p.querySelectorAll('input[type=file]:not([disabled])');
        if (near.length === 1 && isValidFile(near[0])) return near[0];
      }
      throw Error(`元素 [${id}] 附近未找到可用的 file input`);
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
    const active = activeDeep();
    if (isEditable(active)) return true;
    const el = id !== undefined && id !== null ? nodes.get(Number(id))?.ref?.deref() : null;
    if (!el || !el.isConnected) return false;
    let target = isEditable(el) ? el : el.querySelector?.('input:not([type=hidden]),textarea,[contenteditable]:not([contenteditable=false]),[role=textbox],[role=searchbox]');
    if (!target || !isEditable(target)) return false;
    try { target.focus({ preventScroll: true }); } catch { try { target.focus(); } catch {} }
    return isEditable(activeDeep());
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

  // -------------------- Smart Cursor-Ignoring DOM Quiet --------------------
  function waitQuiet(quietMs = 80, maxMs = 600, fastNoChangeMs = 0) {
    return new Promise(resolve => {
      if (!document.documentElement) { resolve({ quiet: true, changed: false, ms: 0 }); return; }
      const started = performance.now();
      let lastChange = started, sawChange = false, settled = false;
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

  // -------------------- Expect / WaitUntil / HTML5 Drag / Virtual List Collector --------------------
  function checkExpect(spec = {}) {
    keepAlive();
    const checks = [];
    let allOk = true;
    if (typeof spec.urlContains === 'string' && spec.urlContains) {
      const pass = location.href.includes(spec.urlContains);
      checks.push({ kind: 'urlContains', expected: spec.urlContains, actual: location.href, ok: pass });
      if (!pass) allOk = false;
    }
    if (typeof spec.selector === 'string' && spec.selector) {
      let found = false;
      try {
        const allRoots = collectRoots();
        const vis = createVisHelper(innerWidth || 1, innerHeight || 1);
        for (const root of allRoots) {
          for (const el of root.querySelectorAll(spec.selector)) {
            if (!isIgnored(el) && vis.visibleRect(el, 'all')) { found = true; break; }
          }
          if (found) break;
        }
      } catch (e) {
        return { ok: false, checks: [{ kind: 'selector', ok: false, error: String(e?.message || e) }], detail: `selector 无效：${e?.message || e}` };
      }
      checks.push({ kind: 'selector', expected: spec.selector, ok: found });
      if (!found) allOk = false;
    }
    const pageText = (typeof spec.text === 'string' || typeof spec.goneText === 'string')
      ? (document.body?.innerText || document.documentElement?.innerText || '')
      : '';
    if (typeof spec.text === 'string' && spec.text) {
      const pass = pageText.includes(spec.text);
      checks.push({ kind: 'text', expected: spec.text, ok: pass });
      if (!pass) allOk = false;
    }
    if (typeof spec.goneText === 'string' && spec.goneText) {
      const pass = !pageText.includes(spec.goneText);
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
    return { ok: allOk, checks, detail: allOk ? 'all checks passed' : `未满足：${failed.join(', ')}` };
  }

  function isHtml5Draggable(id, x, y) {
    let el = (id !== undefined && id !== null) ? nodes.get(Number(id))?.ref?.deref() : null;
    if ((!el || !el.isConnected) && Number.isFinite(x) && Number.isFinite(y)) el = hitDeep(x, y);
    if (!el) return false;
    return Boolean(el.draggable === true || el.closest?.('[draggable="true"]'));
  }

  function html5DragDrop(srcId, x1, y1, dstId, x2, y2) {
    keepAlive();
    let src = (srcId !== undefined && srcId !== null) ? nodes.get(Number(srcId))?.ref?.deref() : null;
    if ((!src || !src.isConnected) && Number.isFinite(x1) && Number.isFinite(y1)) src = hitDeep(x1, y1);
    if (src && !src.draggable && src.closest?.('[draggable="true"]')) src = src.closest('[draggable="true"]');
    let dst = (dstId !== undefined && dstId !== null) ? nodes.get(Number(dstId))?.ref?.deref() : null;
    if ((!dst || !dst.isConnected) && Number.isFinite(x2) && Number.isFinite(y2)) dst = hitDeep(x2, y2);
    if (!src || !dst) return { ok: false, reason: '未找到拖拽起点或终点元素' };
    const dt = new DataTransfer();
    const mk = (type, x, y) => new DragEvent(type, { bubbles: true, cancelable: true, clientX: x, clientY: y, dataTransfer: dt });
    const mx = (x1 + x2) * 0.5, my = (y1 + y2) * 0.5;
    src.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, clientX: x1, clientY: y1, buttons: 1 }));
    src.dispatchEvent(mk('dragstart', x1, y1));
    src.dispatchEvent(mk('drag', mx, my));
    dst.dispatchEvent(mk('dragenter', x2, y2));
    dst.dispatchEvent(mk('dragover', x2, y2));
    dst.dispatchEvent(mk('drop', x2, y2));
    src.dispatchEvent(mk('dragend', x2, y2));
    dst.dispatchEvent(new MouseEvent('mouseup', { bubbles: true, cancelable: true, clientX: x2, clientY: y2 }));
    return { ok: true };
  }

  async function collectList(spec = {}) {
    keepAlive();
    const maxItems = clamp(Number(spec.maxItems) || 200, 1, 2000);
    const maxScrolls = clamp(Number(spec.maxScrolls) || 25, 1, 100);
    const scrollStep = clamp(Number(spec.scrollStep) || 550, 100, 2400);
    let container = null;
    if (spec.id !== undefined && spec.id !== null) {
      container = nodes.get(Number(spec.id))?.ref?.deref() || null;
    } else if (typeof spec.containerSelector === 'string' && spec.containerSelector.trim()) {
      try { container = document.querySelector(spec.containerSelector.trim()); } catch (e) { throw Error(`containerSelector 无效：${e?.message || e}`); }
    } else {
      container = document.querySelector('.ag-body-viewport,[role=grid],[role=treegrid]') || primaryScrollerRef?.deref() || document.scrollingElement || document.documentElement;
    }
    const isDoc = !container || container === document.scrollingElement || container === document.documentElement || container === document.body;
    const searchRoot = isDoc ? (document.body || document.documentElement) : container;
    const defaultSel = '[role=row],[role=listitem],.ag-row,tbody tr,li';
    const itemSel = (typeof spec.itemSelector === 'string' && spec.itemSelector.trim()) ? spec.itemSelector.trim() : defaultSel;
    const seen = new Map();
    const harvest = () => {
      let added = 0;
      let list;
      try { list = searchRoot.querySelectorAll(itemSel); } catch (e) { throw Error(`itemSelector 无效：${e?.message || e}`); }
      for (const el of list) {
        if (seen.size >= maxItems) break;
        if (isIgnored(el)) continue;
        const txt = compact(el.innerText || el.textContent || '', 400);
        if (!txt) continue;
        const cells = Array.from(el.querySelectorAll('td,th,[role=gridcell],[role=cell],.ag-cell'))
          .map(c => compact(c.innerText || c.textContent || '', 160))
          .filter(Boolean);
        const key = el.getAttribute('data-row-id')
          || el.getAttribute('row-id')
          || el.getAttribute('row-index')
          || el.getAttribute('aria-rowindex')
          || el.getAttribute('data-index')
          || txt;
        if (!seen.has(key)) {
          seen.set(key, cells.length ? { key, cells, text: txt } : { key, text: txt });
          added++;
        }
      }
      return added;
    };

    harvest();
    let scrollsDone = 0;
    let emptyStreak = 0;
    let reachedEnd = false;
    for (; scrollsDone < maxScrolls && seen.size < maxItems; scrollsDone++) {
      const before = isDoc ? scrollY : container.scrollTop;
      const maxY = isDoc
        ? Math.max(0, (document.scrollingElement?.scrollHeight || innerHeight) - innerHeight)
        : Math.max(0, container.scrollHeight - container.clientHeight);
      if (before >= maxY - 2 && maxY > 0) { reachedEnd = true; break; }
      if (isDoc) window.scrollBy({ top: scrollStep, behavior: 'instant' });
      else container.scrollBy({ top: scrollStep, behavior: 'instant' });
      await pause(80);
      await nextFrame();
      const added = harvest();
      const after = isDoc ? scrollY : container.scrollTop;
      if (added === 0) {
        emptyStreak++;
        if (emptyStreak >= 2 || Math.abs(after - before) < 2) { reachedEnd = true; break; }
      } else {
        emptyStreak = 0;
      }
    }
    return {
      items: Array.from(seen.values()),
      totalCollected: seen.size,
      scrollsDone,
      reachedEnd,
    };
  }

  async function evalCode(code, timeoutMs = 0) {
    keepAlive();
    try {
      const run = Promise.resolve().then(() => (0, eval)(code));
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
    v: 9,
    h: RUNTIME_HASH,
    observe,
    resolve,
    selectOption,
    setDateLikeValue,
    readEditableValue,
    verifyTyped,
    findFileInput,
    quickState,
    focusEditableTarget,
    ensureCleared,
    focused: focusedInfo,
    overlayState,
    scrollTarget,
    verifyOrFallbackScroll,
    checkExpect,
    isHtml5Draggable,
    html5DragDrop,
    collectList,
    waitQuiet,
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
