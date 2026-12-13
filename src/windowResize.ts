import { invoke } from "@tauri-apps/api/core";

const WINDOW_RESIZE_SETTLE_MS = 180;

let active = false;
let settleTimer: number | undefined;
let cleanup: (() => void) | undefined;
let lastNativeBgKey = "";

/** Returns whether the native window is currently being resized. */
export function isWindowResizing(): boolean {
  return active || document.documentElement.classList.contains("is-window-resizing");
}

function parseCssColorToRgb(raw: string): [number, number, number] | null {
  const value = raw.trim();
  if (!value) return null;
  if (value.startsWith("#")) {
    const hex = value.slice(1);
    if (hex.length === 3) {
      const r = parseInt(hex[0] + hex[0], 16);
      const g = parseInt(hex[1] + hex[1], 16);
      const b = parseInt(hex[2] + hex[2], 16);
      return Number.isNaN(r) || Number.isNaN(g) || Number.isNaN(b) ? null : [r, g, b];
    }
    if (hex.length === 6 || hex.length === 8) {
      const r = parseInt(hex.slice(0, 2), 16);
      const g = parseInt(hex.slice(2, 4), 16);
      const b = parseInt(hex.slice(4, 6), 16);
      return Number.isNaN(r) || Number.isNaN(g) || Number.isNaN(b) ? null : [r, g, b];
    }
    return null;
  }
  const rgbMatch = value.match(/^rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)/i);
  if (rgbMatch) {
    const r = Math.max(0, Math.min(255, Math.round(Number(rgbMatch[1]))));
    const g = Math.max(0, Math.min(255, Math.round(Number(rgbMatch[2]))));
    const b = Math.max(0, Math.min(255, Math.round(Number(rgbMatch[3]))));
    return Number.isNaN(r) || Number.isNaN(g) || Number.isNaN(b) ? null : [r, g, b];
  }
  return null;
}

/**
 * 同步原生 Win32 窗口（WM_ERASEBKGND）与 WebView2 默认底色为当前主题的 --bg，
 * 避免拖动或最大化/还原窗口时露出白色底层闪屏。仅在主题颜色实际变化时调用，绝不在 resize 期间调用。
 */
export function syncNativeWindowBackground(): void {
  if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) return;
  const computed = getComputedStyle(document.documentElement);
  const raw = computed.getPropertyValue("--bg").trim() || computed.backgroundColor;
  const rgb = parseCssColorToRgb(raw);
  if (!rgb) return;
  const key = `${rgb[0]},${rgb[1]},${rgb[2]}`;
  if (key === lastNativeBgKey) return;
  lastNativeBgKey = key;
  void invoke<void>("set_window_background_color", { r: rgb[0], g: rgb[1], b: rgb[2] }).catch(() => {});
}

/**
 * Installs one global resize guard for the app.
 *
 * During a live resize we keep the last rendered frame on screen and let CSS
 * stretch it. Consumers can repaint once the settle timer expires.
 */
export function initWindowResizeGuard(): () => void {
  if (cleanup) return cleanup;

  const root = document.documentElement;
  syncNativeWindowBackground();
  const rafSync = window.requestAnimationFrame(() => syncNativeWindowBackground());
  const themeObserver = new MutationObserver(() => syncNativeWindowBackground());
  themeObserver.observe(root, { attributes: true, attributeFilter: ["data-theme"] });

  const clear = () => {
    settleTimer = undefined;
    active = false;
    root.classList.remove("is-window-resizing");
    root.removeAttribute("data-window-resizing");
  };
  const onResize = () => {
    active = true;
    root.classList.add("is-window-resizing");
    root.setAttribute("data-window-resizing", "true");
    if (settleTimer !== undefined) window.clearTimeout(settleTimer);
    settleTimer = window.setTimeout(clear, WINDOW_RESIZE_SETTLE_MS);
  };

  window.addEventListener("resize", onResize, { passive: true });
  cleanup = () => {
    window.cancelAnimationFrame(rafSync);
    if (settleTimer !== undefined) window.clearTimeout(settleTimer);
    settleTimer = undefined;
    active = false;
    root.classList.remove("is-window-resizing");
    root.removeAttribute("data-window-resizing");
    window.removeEventListener("resize", onResize);
    themeObserver.disconnect();
    cleanup = undefined;
  };
  return cleanup;
}

export { WINDOW_RESIZE_SETTLE_MS };
