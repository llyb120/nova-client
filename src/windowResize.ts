import { getCurrentWindow } from "@tauri-apps/api/window";

const WINDOW_RESIZE_SETTLE_MS = 180;
const appWindow = getCurrentWindow();

let active = false;
let settleTimer: number | undefined;
let cleanup: (() => void) | undefined;
let nativeBackground = "";

/** Returns whether the native window is currently being resized. */
export function isWindowResizing(): boolean {
  return active || document.documentElement.classList.contains("is-window-resizing");
}

/** Keep the native WebView background aligned with the active theme. When WebView2
 * briefly exposes its backing surface during a native resize, it therefore reveals
 * the same color as the page instead of a white default surface. */
function syncNativeWindowBackground(): void {
  const color = getComputedStyle(document.documentElement).getPropertyValue("--bg").trim();
  if (!color || color === nativeBackground) return;
  nativeBackground = color;
  void appWindow.setBackgroundColor(color).catch(() => {});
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
