import { createReel } from "./reel";
import { starts, wipes, chapterAt } from "./timing";

// Like the other Fate canvases, prefer CPU backing on WebView2. A single
// opaque canvas presents the entire composite, including both sides of a cut.
export function mountPlayer(
  canvas: HTMLCanvasElement,
  urls: string[],
  progress: (time: number, ended: boolean) => void,
  failed: () => void,
) {
  const ctx = canvas.getContext("2d", { alpha: false, willReadFrequently: true });
  if (!ctx) {
    failed();
    return;
  }
  const owner = new AbortController();
  const { signal } = owner;
  const plates: HTMLImageElement[] = [];
  const paint = createReel(ctx, plates);
  const pending = new Map<number, HTMLImageElement>();
  const failedPlates = new Set<number>();
  let time = 0,
    end = starts[6],
    speed = 1,
    letters = true,
    running = false;
  let visible = false,
    fonts = false,
    dirty = true,
    lost = false,
    reading = false;
  let width = 0,
    task = 0,
    last = 0,
    reported = -1;
  function request(id: number) {
    if (plates[id] || pending.has(id) || failedPlates.has(id)) return;
    const img = new Image();
    pending.set(id, img);
    img.decoding = "async";
    img.src = urls[id];
    img
      .decode()
      .catch(() => {})
      .then(() => {
        if (signal.aborted || pending.get(id) !== img) return;
        pending.delete(id);
        if (img.naturalWidth) plates[id] = img;
        else failedPlates.add(id);
        sync();
      });
  }

  // Only the transition interval needs two successive acts. Decoding cannot
  // advance the clock: a slow Starlink fetch holds the last completed frame.
  let windowKey = -1;
  function prepare() {
    const act = chapterAt(time);
    const first = time - starts[act] < wipes[act] ? act - 1 : act;
    const required = act === 6 ? 7 : act;
    const ahead = running && act < 5 && time >= starts[act] + 1.5 ? act + 1 : required;
    const key = first * urls.length + ahead;
    if (key !== windowKey) {
      windowKey = key;
      for (let i = 0; i < urls.length; i++) {
        if (i >= first && i <= ahead) continue;
        delete plates[i];
        pending.get(i)?.removeAttribute("src");
        pending.delete(i);
        failedPlates.delete(i);
      }
      for (let i = first; i <= ahead; i++) request(i);
    }
    for (let i = first; i <= required; i++) {
      if (failedPlates.has(i)) {
        running = false;
        failed();
        return false;
      }
      if (!plates[i]) return false;
    }
    return fonts;
  }
  function stop() {
    if (task) cancelAnimationFrame(task);
    task = last = 0;
  }
  function drawable() {
    return !signal.aborted && !lost && !document.hidden && visible && width && !reading;
  }
  function sync() {
    if (!drawable()) {
      stop();
      return;
    }
    if ((running || dirty) && !task) task = requestAnimationFrame(tick);
  }
  function tick(now: number) {
    task = 0;
    if (!drawable()) {
      last = 0;
      return;
    }
    if (running && last && now - last < 1000 / 60 - 1) {
      sync();
      return;
    }
    if (running && last) time = Math.min(end - 0.001, time + (Math.max(0, now - last) * speed) / 1000);
    if (!prepare()) {
      last = 0;
      return;
    }
    if (canvas.width !== width) {
      canvas.width = width;
      canvas.height = (width * 9) / 16;
    }
    paint(time, letters);
    const ended = time >= end - 0.001;
    if (dirty || ended || now - reported >= 80) {
      progress(time, ended);
      reported = now;
    }
    dirty = false;
    if (ended) running = false;
    last = running ? now : 0;
    sync();
  }
  function resize() {
    const w = canvas.clientWidth;
    width = w ? Math.min(1920, Math.max(768, Math.ceil((w * devicePixelRatio) / 16) * 16)) : 0;
    dirty = true;
    sync();
  }
  const resizeObserver = new ResizeObserver(resize);
  const view = new IntersectionObserver((entries) => {
    visible = entries[entries.length - 1].isIntersecting;
    sync();
  });
  resizeObserver.observe(canvas);
  view.observe(canvas);
  document.addEventListener("visibilitychange", sync, { signal });
  canvas.addEventListener(
    "contextlost",
    () => {
      lost = true;
      stop();
    },
    { signal },
  );
  canvas.addEventListener(
    "contextrestored",
    () => {
      lost = false;
      resize();
    },
    { signal },
  );
  Promise.allSettled(["book", "ink", "nar", "print"].map((f) => document.fonts.load("40px Kiri-" + f))).then(() => {
    fonts = true;
    sync();
  });

  return {
    get time() {
      return time;
    },
    update(at: number, play: boolean, book: boolean, showText: boolean, rate: number) {
      end = at >= starts[6] ? starts[7] : starts[6];
      time = Math.min(end - 0.001, Math.max(0, at));
      running = play;
      letters = showText;
      speed = rate;
      reading = book;
      dirty = true;
      if (failedPlates.size) {
        failedPlates.clear();
        windowKey = -1;
      }
      stop();
      sync();
    },
    dispose() {
      owner.abort();
      stop();
      resizeObserver.disconnect();
      view.disconnect();
      for (const image of pending.values()) image.removeAttribute("src");
      pending.clear();
      plates.length = 0;
      canvas.width = canvas.height = 0;
    },
  };
}
