const WINDOW_RESIZE_SETTLE_MS = 180;

let active = false;
let settleTimer: number | undefined;
let cleanup: (() => void) | undefined;

/** Returns whether the native window is currently being resized. */
export function isWindowResizing(): boolean {
  return active || document.documentElement.classList.contains("is-window-resizing");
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
    cleanup = undefined;
  };
  return cleanup;
}

export { WINDOW_RESIZE_SETTLE_MS };
