import { renderSurge } from "./lancer";
import type { Frame } from "./lancer.worker";
import type { Plane } from "./motion";

// Always leave the wide shot in place if the one-off insert fails to load.
export async function loadGaze(intro: boolean) {
  if (!intro) return null;
  const gaze = new Image();
  gaze.src = new URL("../../assets/fate/lancer-gaze.webp", import.meta.url).href;
  await gaze.decode().catch(() => {});
  return gaze.naturalWidth ? gaze : null;
}

export async function lancerHome(ctx: CanvasRenderingContext2D, plane: Plane, intro: boolean, signal: AbortSignal) {
  const gaze = await loadGaze(intro);
  if (signal.aborted) return;
  const canvas = ctx.canvas;
  let worker: Worker | undefined;
  let fallback: ReturnType<typeof renderSurge> | undefined;
  let active: number | undefined;
  let pending: number | undefined;

  function stop() {
    worker?.terminate();
    worker = undefined;
    active = pending = undefined;
  }
  signal.addEventListener("abort", stop, { once: true });

  // Keep the existing visibility-aware clock. While rendering, keep only
  // the latest timestamp and sample the current layout when dispatching.
  function paint(time: number) {
    if (signal.aborted || !plane.scale) return;
    if (!worker) {
      ctx.save();
      ctx.resetTransform();
      ctx.clearRect(0, 0, canvas.width, canvas.height);
      ctx.restore();
      fallback ??= renderSurge(ctx, plane, gaze);
      fallback(time);
      return;
    }
    if (active !== undefined) {
      pending = time;
      return;
    }
    const frame: Frame = { time, plane, dpr: ctx.getTransform().a, width: canvas.width, height: canvas.height };
    active = time;
    worker.postMessage(frame);
  }

  function fail(event: Event) {
    event.preventDefault();
    const time = pending ?? active;
    stop();
    if (time !== undefined) paint(time);
  }

  function present({ data }: MessageEvent<ImageBitmap>) {
    // A resize or theme switch can finish before the previous frame.
    if (worker && data.width === canvas.width && data.height === canvas.height) {
      ctx.save();
      ctx.resetTransform();
      ctx.globalCompositeOperation = "copy";
      ctx.drawImage(data, 0, 0);
      ctx.restore();
    }
    data.close();
    active = undefined;
    if (pending !== undefined) {
      const time = pending;
      pending = undefined;
      paint(time);
    }
  }

  if (typeof Worker !== "undefined" && typeof OffscreenCanvas !== "undefined") {
    let image: ImageBitmap | null = null;
    try {
      image = gaze && await createImageBitmap(gaze);
      if (signal.aborted) {
        image?.close();
        return;
      }
      worker = new Worker(new URL("./lancer.worker.ts", import.meta.url), { type: "module" });
      worker.onerror = worker.onmessageerror = fail;
      worker.onmessage = present;
      worker.postMessage({ gaze: image }, image ? [image] : []);
    } catch {
      image?.close();
      stop();
    }
  }
  return paint;
}
