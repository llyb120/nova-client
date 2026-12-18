import { loadThemeAsset } from "../../themeAssets";
import { cinema } from "./cinema";
import { createEdge, loadInk } from "./edge";
import { createPainter } from "./paint";
import type { Team } from "./teams";

const sources = import.meta.glob<string>("../../assets/shinjuku/*.webp", {
  eager: true,
  query: "?url",
  import: "default",
});

async function decode(id: string, retry: boolean) {
  const image = new Image();
  image.decoding = "async";
  const src = sources[`../../assets/shinjuku/${id}.webp`];
  image.src = retry ? src + "?theme-retry=1" : src;
  await image.decode();
  return image;
}

export type Phase = "loading" | "playing" | "idle" | "error";

/** 新的一组只在首帧就绪后覆盖旧画面。所有可见画布始终使用 CPU。 */
export function mountDuo(
  team: Team,
  compact: boolean,
  base: HTMLCanvasElement,
  effects: HTMLCanvasElement,
  setPhase: (phase: Phase) => void,
  enter: boolean,
  focused: boolean,
) {
  let painter = createPainter(team, base, effects, compact);
  const edge = createEdge(base.parentElement!, compact);
  const reduced = matchMedia("(prefers-reduced-motion: reduce)");
  const film = new AbortController();
  let poster: HTMLImageElement | undefined;
  let reel: ((time: number) => void) | undefined;
  let phase: Phase = "loading";
  let disposed = false, visible = true;
  let frame = 0, timer = 0, elapsed = 0, previous = 0;

  function pause() {
    cancelAnimationFrame(frame);
    clearTimeout(timer);
    previous = 0;
  }
  function refresh() {
    pause();
    if (!disposed && visible && focused && !document.hidden &&
        (phase === "playing" || (phase === "idle" && !reduced.matches))) {
      frame = requestAnimationFrame(tick);
    }
  }
  function idle() {
    if (reduced.matches) return;
    painter.idle(elapsed);
    edge.apply(effects, false);
  }
  function pose() {
    if (!poster) return;
    painter.pose(poster);
    edge.apply(base, false);
    idle();
  }
  function finish() {
    film.abort();
    reel = undefined;
    elapsed = 0;
    if (!poster || disposed) return;
    edge.reset();
    edge.measure();
    pose();
    phase = "idle";
    setPhase(phase);
    refresh();
  }
  function show(image?: ImageBitmap) {
    if (image) {
      if (base.width !== image.width) base.width = image.width;
      if (base.height !== image.height) base.height = image.height;
      const ctx = base.getContext("2d")!;
      ctx.save();
      ctx.resetTransform();
      ctx.globalCompositeOperation = "copy";
      ctx.drawImage(image, 0, 0);
      ctx.restore();
    }
    if (phase !== "playing") {
      effects.getContext("2d")!.clearRect(0, 0, 900, 600);
      edge.measure();
      phase = "playing";
      setPhase(phase);
      refresh();
    }
    edge.apply(base, true);
  }
  function tick(ts: number) {
    if (previous) elapsed += (ts - previous) / 1000;
    previous = ts;
    if (reel) {
      if (elapsed >= painter.duration) return finish();
      reel(elapsed);
      frame = requestAnimationFrame(tick);
    } else {
      idle();
      timer = window.setTimeout(() => { frame = requestAnimationFrame(tick); }, compact ? 48 : 22);
    }
  }

  const loadFrame = (id: string) => loadThemeAsset(retry => decode(id, retry), film.signal);
  async function load() {
    try {
      const [img] = await Promise.all([loadFrame(team.poster), loadInk()]);
      if (disposed) return;
      poster = img;
      if (!enter || reduced.matches || !focused) return finish();
      const keys = team.id === "deepseek"
        ? ["deepseek-a", "deepseek-b"]
        : ["close", "duet", "lead", "end"].map((name) => team.id + "-" + name);
      const images = await Promise.all(keys.map(loadFrame));
      if (disposed || film.signal.aborted) return;
      if (!focused || reduced.matches) return finish();
      const draw = await cinema(team, images, film.signal, show, (time) => {
        painter.cinema(time, images);
        show();
      });
      if (disposed || film.signal.aborted) return;
      reel = draw;
      reel(0);
    } catch (error) {
      if (disposed) return;
      console.warn("算力回战画面载入失败", error);
      if (poster) finish();
      else setPhase("error");
    }
  }
  const observer = new IntersectionObserver(([entry]) => {
    visible = entry.isIntersecting;
    refresh();
  });
  observer.observe(base);
  function layout() {
    if (!disposed && edge.measure() && phase === "idle") pose();
  }
  function restore() {
    painter = createPainter(team, base, effects, compact);
    if (phase === "idle") pose();
    else if (phase === "playing") reel?.(elapsed);
  }
  base.addEventListener("contextrestored", restore);
  effects.addEventListener("contextrestored", restore);
  const resize = new ResizeObserver(layout);
  resize.observe(base);
  const motionChanged = () => {
    enter = false;
    if (poster) finish();
  };
  reduced.addEventListener("change", motionChanged);
  document.addEventListener("visibilitychange", refresh);
  void load();
  return {
    layout,
    focus(value: boolean) {
      focused = value;
      if (!value && poster && phase !== "idle") finish();
      else refresh();
    },
    dispose() {
      disposed = true;
      film.abort();
      pause();
      observer.disconnect();
      resize.disconnect();
      base.removeEventListener("contextrestored", restore);
      effects.removeEventListener("contextrestored", restore);
      document.removeEventListener("visibilitychange", refresh);
      reduced.removeEventListener("change", motionChanged);
    },
  };
}
