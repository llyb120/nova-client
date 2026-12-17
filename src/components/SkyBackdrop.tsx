import { createSignal, onSettled } from "solid-js";
import { readBackdropTheme, resolveCanvasBackdropSurface, STAR_MAP_UPDATE_MS } from "../canvasTranscript/base";
import type { SkyFrame } from "../canvasTranscript/starMap";
import { mountZhaolieBackdrop } from "../zhaolieBackdrop";
import { isWindowResizing, WINDOW_RESIZE_SETTLE_MS } from "../windowResize";

// 每扇窗口只有一个天空背景。首页只消费实际贴到屏幕上的那一帧。
const [visibleSky, setVisibleSky] = createSignal<SkyFrame>();
export { visibleSky };

/**
 * 全局星野背景：整扇窗口只有这一张画布，压在应用层之下，侧栏（历史会话）也能透出银河。
 * 暗色主题才画星图（paintStarMap 按底色亮度自行跳过浅色主题）。
 */
export function SkyBackdrop(props: { atlas?: boolean }) {
  let canvasEl!: HTMLCanvasElement;
  let conanGlCanvasEl!: HTMLCanvasElement;
  let zhaolieCanvasEl!: HTMLCanvasElement;
  onSettled(() => {
    const disposeZhaolie = mountZhaolieBackdrop(zhaolieCanvasEl, conanGlCanvasEl);
    let resizeTimer: number | undefined;
    let disposed = false;
    const paint = () => {
      if (disposed || document.hidden || isWindowResizing()) return;
      const activeTheme = document.documentElement.dataset.theme;
      if (activeTheme && activeTheme !== "ink-dark") {
        setVisibleSky(undefined);
        return;
      }
      const canvas = canvasEl;
      const atlas = canvas.hasAttribute("data-atlas");
      const w = window.innerWidth;
      const h = window.innerHeight;
      if (!w || !h) return;
      // 先在离屏构建好目标位图，再原子调整 canvas 尺寸并立即 drawImage，避免尺寸变更瞬间黑闪。
      const { surface, sky, pixelW, pixelH, dpr } = resolveCanvasBackdropSurface(
        w,
        h,
        { ...readBackdropTheme(), atlas },
        Date.now(),
        paint,
        () => !disposed && !document.hidden &&
          document.documentElement.dataset.theme === activeTheme && canvas.hasAttribute("data-atlas") === atlas,
      );
      if (canvas.width !== pixelW || canvas.height !== pixelH) {
        canvas.width = pixelW;
        canvas.height = pixelH;
      }
      const ctx = canvas.getContext("2d", { alpha: false });
      if (!ctx) return;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.drawImage(surface, 0, 0, pixelW, pixelH, 0, 0, w, h);
      setVisibleSky(sky);
    };
    paint();
    // 拖动窗口时先让 CSS 拉伸旧位图，停手后再按新尺寸重绘一次，避免连续重建整幅星图。
    const onResize = () => {
      if (resizeTimer !== undefined) window.clearTimeout(resizeTimer);
      resizeTimer = window.setTimeout(() => {
        resizeTimer = undefined;
        paint();
      }, WINDOW_RESIZE_SETTLE_MS + 40);
    };
    window.addEventListener("resize", onResize);
    document.addEventListener("visibilitychange", paint);
    // 主题切换时立即按新配色重绘，不等低频星图定时器。
    const mo = new MutationObserver(paint);
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    mo.observe(canvasEl, { attributes: true, attributeFilter: ["data-atlas"] });
    const starMapTimer = window.setInterval(() => {
      if (!document.hidden) paint();
    }, STAR_MAP_UPDATE_MS);
    return () => {
      disposed = true;
      setVisibleSky(undefined);
      disposeZhaolie();
      if (resizeTimer !== undefined) window.clearTimeout(resizeTimer);
      window.removeEventListener("resize", onResize);
      document.removeEventListener("visibilitychange", paint);
      mo.disconnect();
      window.clearInterval(starMapTimer);
    };
  });

  return (
    <>
      <canvas ref={canvasEl} class="sky-backdrop" data-atlas={props.atlas ? "" : undefined} aria-hidden="true" />
      <div class="dawn-backdrop" aria-hidden="true" />
      <div class="rainbow-backdrop" aria-hidden="true" />
      <div class="gujian-dark-backdrop" aria-hidden="true" />
      <div class="gujian-light-backdrop" aria-hidden="true" />
      <div class="nanyuan-dark-backdrop" aria-hidden="true" />
      <div class="nanyuan-light-backdrop" aria-hidden="true" />
      <div class="zhaolie-dark-backdrop" aria-hidden="true" />
      <div class="zhaolie-light-backdrop" aria-hidden="true" />
      <div class="nyanko-light-backdrop" aria-hidden="true" />
      <div class="nyanko-dark-backdrop" aria-hidden="true" />
      <div class="kid-dark-backdrop" aria-hidden="true" />
      <div class="haibara-light-backdrop" aria-hidden="true" />
      <canvas ref={conanGlCanvasEl} class="conan-webgl-canvas" aria-hidden="true" />
      <canvas ref={zhaolieCanvasEl} class="zhaolie-ambient-canvas" aria-hidden="true" />
    </>
  );
}
