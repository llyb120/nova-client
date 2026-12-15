import { createPainter } from "./paint";
import type { Team } from "./teams";

const sources = import.meta.glob<string>("../../assets/shinjuku/*.webp", {
  eager: true,
  query: "?url",
  import: "default",
});

async function decode(id: string) {
  const image = new Image();
  image.decoding = "async";
  image.src = sources[`../../assets/shinjuku/${id}.webp`];
  await image.decode();
  return image;
}

export type Phase = "loading" | "playing" | "idle" | "error";

/** 一组画面只持有自己的时钟。切换时销毁旧时钟，迟到的解码结果不能覆盖新模型。 */
export function mountDuo(
  team: Team,
  compact: boolean,
  base: HTMLCanvasElement,
  effects: HTMLCanvasElement,
  setPhase: (phase: Phase) => void,
  enter: boolean,
  focused: boolean,
) {
  const painter = createPainter(team, base, effects, compact);
  const reduced = matchMedia("(prefers-reduced-motion: reduce)");
  let poster: HTMLImageElement | undefined;
  let reel: HTMLImageElement[] | undefined;
  let disposed = false,
    visible = true;
  let frame = 0,
    timer = 0,
    elapsed = 0,
    previous = 0;
  function pause() {
    cancelAnimationFrame(frame);
    clearTimeout(timer);
    previous = 0;
  }
  function refresh() {
    pause();
    if (!disposed && visible && focused && !document.hidden && poster && (reel || !reduced.matches)) {
      frame = requestAnimationFrame(tick);
    }
  }
  function finish() {
    reel = undefined;
    elapsed = 0;
    if (!poster) return;
    painter.pose(poster);
    if (!reduced.matches) painter.idle(0);
    setPhase("idle");
    refresh();
  }
  function tick(ts: number) {
    if (previous) elapsed += (ts - previous) / 1000;
    previous = ts;
    if (reel) {
      if (elapsed >= painter.duration) return finish();
      painter.cinema(elapsed, reel);
      frame = requestAnimationFrame(tick);
    } else {
      painter.idle(elapsed);
      timer = window.setTimeout(
        () => {
          frame = requestAnimationFrame(tick);
        },
        compact ? 48 : 22,
      );
    }
  }

  async function load() {
    try {
      const img = await decode(team.poster);
      if (disposed) return;
      poster = img;
      if (!enter || reduced.matches || !focused) return finish();
      const keys =
        team.id === "deepseek"
          ? ["deepseek-a", "deepseek-b"]
          : ["close", "duet", "lead", "end"].map((name) => team.id + "-" + name);
      const images = await Promise.all(keys.map(decode));
      if (disposed) return;
      if (!enter || !focused || reduced.matches) return finish();
      reel = images;
      elapsed = 0;
      painter.cinema(0, reel);
      setPhase("playing");
      refresh();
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
  const motionChanged = () => {
    enter = false;
    if (poster) finish();
  };
  reduced.addEventListener("change", motionChanged);
  document.addEventListener("visibilitychange", refresh);
  void load();
  return {
    focus(value: boolean) {
      focused = value;
      if (!value && reel) finish();
      else refresh();
    },
    dispose() {
      disposed = true;
      pause();
      observer.disconnect();
      document.removeEventListener("visibilitychange", refresh);
      reduced.removeEventListener("change", motionChanged);
    },
  };
}
