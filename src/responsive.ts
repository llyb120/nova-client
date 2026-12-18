import { createSignal } from "solid-js";
import { isWebStarlinkMode } from "./starlink/env";

// 小尺寸的原生桌面窗口继续使用 Nova 的分屏布局。
const [isMobileViewport, setMobile] = createSignal(false);
const [isTouchDevice, setTouch] = createSignal(false);
const [mobileNavOpen, setMobileNavOpen] = createSignal(false);
export { isMobileViewport, isTouchDevice, mobileNavOpen, setMobileNavOpen };

export function initResponsiveLayout(): void {
  if (!isWebStarlinkMode()) return;
  const root = document.documentElement;
  root.dataset.web = "1";
  const mobile = window.matchMedia("(max-width: 768px), (max-height: 500px) and (pointer: coarse)");
  const touch = window.matchMedia("(pointer: coarse)");
  const sync = () => {
    setMobile(mobile.matches);
    setTouch(touch.matches);
    if (mobile.matches) root.dataset.mobile = "1";
    else {
      delete root.dataset.mobile;
      setMobileNavOpen(false);
    }
  };
  sync();
  mobile.addEventListener("change", sync);
  touch.addEventListener("change", sync);

  // iOS 在输入时会平移视觉视口，键盘收起时需要同步清掉偏移。
  let pending = 0;
  const update = () => {
    pending = 0;
    const viewport = window.visualViewport;
    if (viewport && viewport.scale !== 1) return;
    const height = Math.round(viewport?.height ?? window.innerHeight);
    if (height > 0) root.style.setProperty("--app-height", height + "px");
    root.style.setProperty("--app-top", Math.round(viewport?.offsetTop ?? 0) + "px");
  };
  const schedule = () => { if (!pending) pending = requestAnimationFrame(update); };
  update();
  window.addEventListener("resize", schedule, { passive: true });
  window.visualViewport?.addEventListener("resize", schedule, { passive: true });
  window.visualViewport?.addEventListener("scroll", schedule, { passive: true });
  window.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && mobileNavOpen()) setMobileNavOpen(false);
  });
}
