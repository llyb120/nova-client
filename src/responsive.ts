import { createEffect, createSignal } from "solid-js";
import { isWebStarlinkMode } from "./starlink/env";

// 小尺寸的原生桌面窗口继续使用 Nova 的分屏布局。
const [isMobileViewport, setMobile] = createSignal(false);
const [isTouchDevice, setTouch] = createSignal(false);
const [mobileNavOpen, setMobileNavOpen] = createSignal(false);
export const [mobileTabMenu, setMobileTabMenu] = createSignal<string | null>(null);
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
      setMobileTabMenu(null);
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
    // The software keyboard can shrink only the visual viewport. In that
    // case a max-height media query would still match the full screen.
    root.toggleAttribute("data-short-viewport", mobile.matches && height > 0 && height <= 440);
    const heightChanged = height > 0 && root.style.getPropertyValue("--app-height") !== height + "px";
    if (height > 0) root.style.setProperty("--app-height", height + "px");
    root.style.setProperty("--app-top", Math.round(viewport?.offsetTop ?? 0) + "px");
    if (heightChanged && mobile.matches) {
      // Chromium can leave the focused preset below the newly resized
      // scrollport. Don't move it while the user is just scrolling.
      document.querySelector<HTMLElement>(".terminal-settings .field-input:focus")
        ?.scrollIntoView({ block: "nearest", inline: "nearest" });
    }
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

// 只移动标签条本身。scrollIntoView 还可能滚动外层工作区或移动键盘上方的视觉视口。
function revealTab(strip: HTMLElement, selector: string): void {
  if (!strip.isConnected) return;
  const tab = strip.querySelector<HTMLElement>(selector);
  if (!tab || strip.scrollWidth <= strip.clientWidth) return;
  const rect = tab.getBoundingClientRect();
  const bounds = strip.getBoundingClientRect();
  if (rect.left < bounds.left || rect.right > bounds.right) {
    strip.scrollLeft += rect.left - bounds.left - (bounds.width - rect.width) / 2;
  }
}

// 旋转或从隐藏面板恢复时也要露出选中项。只观察当前标签和条宽，画面轮询不触发布局读取。
export function watchMobileTab(getStrip: () => HTMLElement, selector: string, selection: () => string) {
  createEffect(() => isMobileViewport() ? selection() : null, key => {
    if (key === null) return;
    const strip = getStrip();
    const observer = new ResizeObserver(() => revealTab(strip, selector));
    observer.observe(strip);
    return () => observer.disconnect();
  });
}
