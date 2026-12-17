import type { Plane } from "./motion";
import { renderSurge } from "./lancer";

export interface Frame {
  width: number;
  height: number;
  dpr: number;
  plane: Plane;
  time: number;
}

const canvas = new OffscreenCanvas(1, 1);
const ctx = canvas.getContext("2d", { willReadFrequently: true })!;
const plane: Plane = { x: 0, y: 0, w: 0, h: 0, scale: 0 };
let draw: ReturnType<typeof renderSurge>;

self.onmessage = ({ data }: MessageEvent<{ gaze: ImageBitmap | null } | Frame>) => {
  if ("gaze" in data) {
    draw = renderSurge(ctx, plane, data.gaze);
    return;
  }
  const { width, height, dpr, time } = data;
  if (canvas.width !== width) canvas.width = width;
  if (canvas.height !== height) canvas.height = height;
  Object.assign(plane, data.plane);
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  draw(time);
  // Transferring leaves a fresh transparent backing store for the next frame.
  const image = canvas.transferToImageBitmap();
  self.postMessage(image, { transfer: [image] });
};
