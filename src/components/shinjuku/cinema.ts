import { teams, type Team } from "./teams";
import type { Start } from "./stage.worker";

// Worker 只在演出期间持有分镜，不接管页面上的画布。最多一帧在途，
// 算不过来时只保留最新的时间点，杜绝切换模型后回放积压帧。
export async function cinema(
  team: Team,
  images: HTMLImageElement[],
  signal: AbortSignal,
  present: (image: ImageBitmap) => void,
  local: (time: number) => void,
) {
  if (typeof Worker === "undefined" || typeof OffscreenCanvas === "undefined" ||
      typeof createImageBitmap === "undefined") return local;
  let worker: Worker | undefined;
  let active: number | undefined, pending: number | undefined;
  function stop() {
    worker?.terminate();
    worker = undefined;
    active = pending = undefined;
  }
  function fail(event?: Event) {
    event?.preventDefault();
    const time = pending ?? active;
    stop();
    if (!signal.aborted && time !== undefined) local(time);
  }
  function draw(t: number) {
    if (signal.aborted) return;
    if (!worker) return local(t);
    if (active !== undefined) pending = t;
    else {
      active = t;
      worker.postMessage(t);
    }
  }
  function receive({ data }: MessageEvent<ImageBitmap | null>) {
    if (!data) return fail();
    if (worker && !signal.aborted) present(data);
    data.close();
    active = undefined;
    if (worker && pending !== undefined) {
      const t = pending;
      pending = undefined;
      draw(t);
    }
  }

  let sheets: ImageBitmap[] = [];
  try {
    sheets = await Promise.all(images.map(image => createImageBitmap(image)));
    if (signal.aborted) return local;
    worker = new Worker(new URL("./stage.worker.ts", import.meta.url), { type: "module" });
    signal.addEventListener("abort", stop, { once: true });
    worker.onmessage = receive;
    worker.onerror = fail;
    worker.onmessageerror = fail;
    const message: Start = { index: teams.indexOf(team), sheets };
    worker.postMessage(message, sheets);
    return draw;
  } catch {
    stop();
    return local;
  } finally {
    if (!worker) for (const image of sheets) image.close();
  }
}
