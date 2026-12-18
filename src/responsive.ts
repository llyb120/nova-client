import { createEffect, createSignal, onSettled } from "solid-js";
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

// 同一文档内只为浮层保留一个返回位置。层间切换、关闭标签都不把会话历史写入 URL。
export function mountMobileBack(getDismiss: () => (() => void) | undefined) {
  const marker = "novaMobileOverlay";
  let dismiss: (() => void) | undefined;
  let removing = false;
  let pushed = false;
  const sync = () => {
    if (removing) return;
    if (dismiss && !pushed) {
      if (!history.state?.[marker]) history.pushState({ ...history.state, [marker]: true }, "");
      pushed = true;
    } else if (!dismiss && pushed && history.state?.[marker]) {
      removing = true;
      history.back();
    }
  };
  const pop = () => {
    if (!removing && pushed && !history.state?.[marker]) dismiss?.();
    pushed = false;
    removing = false;
    queueMicrotask(sync);
  };
  createEffect(() => isMobileViewport() ? getDismiss() : undefined, (next) => {
    dismiss = next;
    sync();
  });
  onSettled(() => {
    window.addEventListener("popstate", pop);
    return () => window.removeEventListener("popstate", pop);
  });
}
