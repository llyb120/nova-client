import { createSignal, onSettled } from "solid-js";
export type Mode = "on" | "off";
const preference = "fd:fate:motion";
const [selected, setSelected] = createSignal<Mode>(
  localStorage.getItem(preference) === "off" ? "off" : "on",
);
export const labels: Record<Mode, string> = { on: "特效开", off: "特效关" };
export function nextMode() {
  const mode: Mode = selected() === "on" ? "off" : "on";
  setSelected(mode);
  localStorage.setItem(preference, mode);
}
export function useMode() {
  const mq = matchMedia("(prefers-reduced-motion: reduce)");
  const [reduce, setReduce] = createSignal(mq.matches);
  onSettled(() => {
    const update = () => setReduce(mq.matches);
    mq.addEventListener("change", update);
    return () => mq.removeEventListener("change", update);
  });
  return () => (reduce() ? ("off" as const) : selected());
}

export interface Plane {
  x: number;
  y: number;
  w: number;
  h: number;
  scale: number;
}
export interface Painter {
  // A textured canvas can share the image's CSS crop and source dimensions.
  source?: HTMLImageElement;
  layout?: () => void;
  paint: (seconds: number, width: number, height: number) => void;
}

// One clock per mounted surface. Pauses in hidden/offscreen tabs or while scrolling chat; typing never stops it.
export function animate(
  canvas: HTMLCanvasElement,
  chat: boolean,
  mode: Mode,
  init: (ctx: CanvasRenderingContext2D, signal: AbortSignal) => Promise<Painter>,
) {
  const owner = new AbortController(),
    { signal } = owner;
  const scope = canvas.closest(chat ? ".chat-primary" : ".home")!;
  let frame = 0,
    previous = 0,
    seconds = 0,
    width = 0,
    height = 0,
    dpr = 1,
    awake = true,
    quiet = false;
  let timer: number | undefined, painter: Painter | undefined;
  let fadeBottom = false;
  let fadeGradient: CanvasGradient | null = null;
  // Keep 2D weather/banner canvases CPU-backed so Windows WebView2 / Intel D3D11
  // never promotes an offscreen GPU canvas RenderPass (which triggers
  // SkiaOutputSurfaceImpl::BeginPaintRenderPass CHECK(!current_paint_) GPU crashes).
  const ctx = canvas.getContext("2d", { willReadFrequently: true });
  const duration = document.documentElement.dataset.theme === "fate-archer" ? 2050 : 2950;
  let start = performance.now();
  const clear = () => ctx?.clearRect(0, 0, width, height);
  function canRun() {
    return Boolean(painter && ctx && !ctx.isContextLost?.() && !signal.aborted && !document.hidden && awake && !quiet && width && height);
  }
  function renderFrame() {
    if (!painter || !ctx || ctx.isContextLost?.()) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    painter.paint(seconds, width, height);
    if (fadeGradient) {
      const y0 = height * 0.76;
      ctx.save();
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.beginPath();
      ctx.rect(0, y0, width, height - y0);
      ctx.clip();
      ctx.globalCompositeOperation = "destination-in";
      ctx.fillStyle = fadeGradient;
      ctx.fillRect(0, y0, width, height - y0);
      ctx.restore();
    }
  }
  function pause() {
    if (frame) cancelAnimationFrame(frame);
    frame = 0;
    previous = 0;
    if (chat) clear();
  }
  function sync() {
    if (!canRun()) {
      pause();
      return;
    }
    if (!frame) frame = requestAnimationFrame(tick);
  }
  function tick(now: number) {
    frame = 0;
    if (!previous || now - previous >= (chat && now - start > duration ? 48 : 32)) {
      if (previous) seconds += Math.min((now - previous) / 1000, 0.125);
      previous = now;
      renderFrame();
    }
    sync();
  }
  function measure() {
    width = canvas.clientWidth;
    height = canvas.clientHeight;
    dpr = Math.min(devicePixelRatio, chat ? 1.65 : 2);
    if (painter?.source && width && height) {
      const { naturalWidth, naturalHeight } = painter.source;
      dpr = Math.min(1, dpr * Math.max(width / naturalWidth, height / naturalHeight));
      width = naturalWidth;
      height = naturalHeight;
    }
    const w = Math.round(width * dpr),
      h = Math.round(height * dpr);
    const resized = canvas.width !== w || canvas.height !== h;
    if (resized) {
      canvas.width = w;
      canvas.height = h;
      ctx?.setTransform(dpr, 0, 0, dpr, 0, 0);
    }
    const nextFade = !chat && height > 0 && getComputedStyle(canvas).getPropertyValue("--fate-weather-fade").trim() !== "0";
    const fadeChanged = nextFade !== fadeBottom;
    fadeBottom = nextFade;
    if (fadeBottom && ctx) {
      const g = ctx.createLinearGradient(0, height * 0.76, 0, height);
      g.addColorStop(0, "#000");
      g.addColorStop(1, "rgba(0,0,0,0)");
      fadeGradient = g;
    } else {
      fadeGradient = null;
    }
    painter?.layout?.();
    if ((resized || fadeChanged) && canRun()) renderFrame();
    sync();
  }
  function silent() {
    quiet = true;
    pause();
    scope.classList.remove("fate-arrive");
    clearTimeout(timer);
    timer = window.setTimeout(() => {
      quiet = false;
      sync();
    }, 660);
  }
  function burst() {
    if (quiet || document.hidden || mode === "off" || signal.aborted) return;
    start = performance.now();
    scope.classList.remove("fate-arrive");
    requestAnimationFrame(() => {
      if (!signal.aborted && !quiet) scope.classList.add("fate-arrive");
    });
    sync();
  }
  const resize = new ResizeObserver(measure);
  const visibility = new IntersectionObserver((entries) => {
    awake = entries[entries.length - 1].isIntersecting;
    sync();
  });
  if (mode !== "off" && ctx) {
    resize.observe(canvas);
    visibility.observe(canvas);
    canvas.addEventListener("contextlost", pause, { signal });
    canvas.addEventListener("contextrestored", sync, { signal });
    document.addEventListener("visibilitychange", sync, { signal });
    if (chat) {
      scope.addEventListener("wheel", silent, { signal, passive: true });
      scope.addEventListener("touchmove", silent, { signal, passive: true });
    }
    init(ctx, signal)
      .then((p) => {
        if (!signal.aborted) {
          painter = p;
          measure();
        }
      })
      .catch((error) => {
        if (!signal.aborted) console.warn("Fate animation unavailable", error);
      });
  }
  return {
    measure,
    burst,
    progress: () => Math.min(1, (performance.now() - start) / duration),
    dispose() {
      owner.abort();
      pause();
      clearTimeout(timer);
      resize.disconnect();
      visibility.disconnect();
      scope.classList.remove("fate-arrive");
      canvas.width = canvas.height = 0;
    },
  };
}
