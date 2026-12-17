import inkUrl from "./ink.svg";

let ink: HTMLImageElement | undefined;
export function loadInk() {
  if (!ink) {
    ink = new Image(1200, 800);
    ink.src = inkUrl;
  }
  return ink.decode().catch(() => {});
}

// 复用原来的飞白和渐变。在 CPU 画布内处理边缘，不让 WebView2 为
// 持续更新的画布建立带 CSS mask 的 GPU RenderPass。
export function createEdge(picture: HTMLElement, compact: boolean) {
  let width = 0, height = 0, bottom = false, focus = 0;
  const masks = new Map<HTMLCanvasElement, { mask: HTMLCanvasElement; top: number }>();
  function measure() {
    const style = getComputedStyle(picture);
    const w = picture.clientWidth, h = picture.clientHeight;
    const vertical = style.getPropertyValue("--sj-bottom-fade").trim() === "1";
    const y = parseFloat(style.getPropertyValue("--sj-focus") || "4") / 100;
    if (w === width && h === height && vertical === bottom && y === focus) return false;
    width = w;
    height = h;
    bottom = vertical;
    focus = y;
    masks.clear();
    return true;
  }

  function makeMask(canvas: HTMLCanvasElement, playing: boolean) {
    // object-fit: cover 会在不同窗口宽度下裁去上下或两边，渐变以可见区域为准。
    const scale = Math.max(width / canvas.width, height / canvas.height) || 1;
    const w = width / scale, h = height / scale;
    const x = (canvas.width - w) / 2;
    const y = (canvas.height - h) * (compact ? (playing ? .34 : focus) : .5);
    const banner = compact && playing;
    const mask = document.createElement("canvas");
    mask.width = bottom ? canvas.width : Math.ceil(x + w * (banner ? .21 : .36));
    mask.height = bottom ? Math.ceil(h * .22) : canvas.height;
    const c = mask.getContext("2d", { willReadFrequently: true })!;
    const gradient = bottom ? c.createLinearGradient(0, mask.height, 0, 0)
      : c.createLinearGradient(x, 0, x + w, 0);
    if (bottom || banner) {
      gradient.addColorStop(0, "transparent");
      gradient.addColorStop(bottom ? 1 : .21, "black");
    } else {
      gradient.addColorStop(0, "#0001");
      gradient.addColorStop(.14, "#0009");
      gradient.addColorStop(.30, "black");
    }
    c.fillStyle = gradient;
    c.fillRect(0, 0, mask.width, mask.height);
    if (!bottom && !banner && ink?.naturalWidth) {
      c.globalCompositeOperation = "destination-in";
      c.drawImage(ink, x, y, w, h);
    }
    // 缓存需要擦除的部分，逐帧只混合边缘所在的矩形。
    c.globalCompositeOperation = "source-out";
    c.fillStyle = "black";
    c.fillRect(0, 0, mask.width, mask.height);
    return { mask, top: bottom ? Math.floor(y + h) - mask.height : 0 };
  }

  function apply(canvas: HTMLCanvasElement, playing: boolean) {
    if (!width || !height) return;
    let entry = masks.get(canvas);
    if (!entry) {
      entry = makeMask(canvas, playing);
      masks.set(canvas, entry);
    }
    const { mask, top } = entry;
    const ctx = canvas.getContext("2d")!;
    ctx.save();
    ctx.resetTransform();
    ctx.globalCompositeOperation = "destination-out";
    ctx.drawImage(mask, 0, top);
    ctx.restore();
  }
  return { measure, apply, reset: () => masks.clear() };
}
