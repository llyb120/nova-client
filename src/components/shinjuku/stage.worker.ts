import { createPainter } from "./paint";
import { teams } from "./teams";
import brush from "../../assets/shinjuku/ma.woff?url";

export type Start = { index: number; sheets: ImageBitmap[] };

const base = new OffscreenCanvas(1, 1);
let sheets: ImageBitmap[];
let painter: ReturnType<typeof createPainter>;

self.onmessage = ({ data }: MessageEvent<Start | number>) => {
  if (typeof data !== "number") {
    sheets = data.sheets;
    painter = createPainter(teams[data.index], base, new OffscreenCanvas(1, 1), true);
    const face = new FontFace("ShinjukuBrush", `url("${brush}")`);
    (self as typeof self & { fonts: FontFaceSet }).fonts.add(face);
    void face.load().catch(() => self.postMessage(null));
    return;
  }
  painter.cinema(data, sheets);
  const frame = base.transferToImageBitmap();
  self.postMessage(frame, { transfer: [frame] });
};
