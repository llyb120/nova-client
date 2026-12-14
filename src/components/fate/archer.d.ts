import type { Plane, Painter } from "./motion";
export function createWind(
  film: HTMLElement,
  src: HTMLImageElement,
  ctx: CanvasRenderingContext2D,
  plane: Plane,
  signal: AbortSignal,
): Painter;
