import { createSignal, onSettled } from "solid-js";
const modes = ["work", "ambient", "off"] as const;
export type Mode = (typeof modes)[number];
const preference = "fd:fate:motion";
const [selected, setSelected] = createSignal<Mode>(
  modes.find((m) => m === localStorage.getItem(preference)) ?? "work",
);
export const labels = { work: "工作模式", ambient: "持续特效", off: "关闭特效" };
export function nextMode() {
  const mode = modes[(modes.indexOf(selected()) + 1) % modes.length];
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
  layout?: () => void;
  paint: (seconds: number, width: number, height: number) => void;
}

// One clock per mounted surface. No polling in idle chat, hidden tabs or during input.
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
    awake = true,
    quiet = false;
  let timer: number | undefined, painter: Painter | undefined;
  const ctx = canvas.getContext("2d");
  const duration = document.documentElement.dataset.theme === "fate-archer" ? 2050 : 2950;
  let start = performance.now();
  const clear = () => ctx?.clearRect(0, 0, width, height);
  function pause() {
    if (frame) cancelAnimationFrame(frame);
    frame = 0;
    previous = 0;
    if (chat) clear();
  }
  function sync() {
    if (
      !painter ||
      signal.aborted ||
      document.hidden ||
      !awake ||
      quiet ||
      !width ||
      !height ||
      (chat && mode === "work" && performance.now() - start >= duration)
    ) {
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
      painter?.paint(seconds, width, height);
    }
    sync();
  }
  function measure() {
    width = canvas.clientWidth;
    height = canvas.clientHeight;
    const dpr = Math.min(devicePixelRatio, chat ? 1.65 : 2);
    const w = Math.round(width * dpr),
      h = Math.round(height * dpr);
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
      ctx?.setTransform(dpr, 0, 0, dpr, 0, 0);
    }
    painter?.layout?.();
    sync();
  }
  function silent(e: Event) {
    if (e.type === "input" && !(e.target instanceof HTMLTextAreaElement || e.target instanceof HTMLInputElement))
      return;
    quiet = true;
    pause();
    if (chat) scope.classList.remove("fate-arrive");
    clearTimeout(timer);
    timer = window.setTimeout(
      () => {
        quiet = false;
        sync();
      },
      e.type === "input" ? 1200 : 660,
    );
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
    document.addEventListener("visibilitychange", sync, { signal });
    scope.addEventListener("input", silent, { signal });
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
