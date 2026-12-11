/**
 * 响应式视口与移动端抽屉状态管理。
 *
 * 约定：
 *   - 移动端断点 `<= 768px`：在 `<html>` 上标记 `data-mobile="1"`，启用抽屉式侧栏、紧凑顶栏、全屏弹窗。
 *   - 同步 `window.visualViewport.height` 到 `--app-height`，确保手机软键盘弹出时输入框贴紧键盘上方、顶栏不被顶出视口。
 *   - 桌面小窗（如现有 640×470 无 JS 静态布局测试）不依赖本模块也不会被破坏。
 */
import { createSignal } from "solid-js";
import { isWebStarlinkMode } from "./starlink/env";

export const MOBILE_QUERY = "(max-width: 768px)";
const TOUCH_QUERY = "(hover: none), (pointer: coarse)";

function queryMatches(query: string): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") return false;
  return window.matchMedia(query).matches;
}

const [isMobileViewport, setIsMobileViewport] = createSignal<boolean>(queryMatches(MOBILE_QUERY));
const [isTouchDevice, setIsTouchDevice] = createSignal<boolean>(queryMatches(TOUCH_QUERY));
const [mobileNavOpen, setMobileNavOpenRaw] = createSignal<boolean>(false);

export { isMobileViewport, isTouchDevice, mobileNavOpen };

export function setMobileNavOpen(open: boolean): void {
  setMobileNavOpenRaw(open && isMobileViewport());
}

export function toggleMobileNav(): void {
  setMobileNavOpen(!mobileNavOpen());
}

export function closeMobileNav(): void {
  if (mobileNavOpen()) setMobileNavOpenRaw(false);
}

let initialized = false;

function syncDocumentAttrs(mobile: boolean): void {
  if (typeof document === "undefined") return;
  if (mobile) document.documentElement.dataset.mobile = "1";
  else delete document.documentElement.dataset.mobile;
  if (isWebStarlinkMode()) document.documentElement.dataset.web = "1";
  else delete document.documentElement.dataset.web;
}

function syncAppHeight(): void {
  if (typeof window === "undefined" || typeof document === "undefined") return;
  const vv = window.visualViewport;
  const height = vv ? Math.round(vv.height) : window.innerHeight;
  if (height > 0) {
    document.documentElement.style.setProperty("--app-height", `${height}px`);
  }
}

export function initResponsiveLayout(): void {
  if (initialized || typeof window === "undefined") return;
  initialized = true;

  const mobileMq = typeof window.matchMedia === "function" ? window.matchMedia(MOBILE_QUERY) : null;
  const touchMq = typeof window.matchMedia === "function" ? window.matchMedia(TOUCH_QUERY) : null;

  const applyMobile = (matches: boolean) => {
    setIsMobileViewport(matches);
    syncDocumentAttrs(matches);
    if (!matches) setMobileNavOpenRaw(false);
  };

  applyMobile(mobileMq ? mobileMq.matches : window.innerWidth <= 768);
  setIsTouchDevice(touchMq ? touchMq.matches : false);
  syncAppHeight();

  mobileMq?.addEventListener("change", (event) => applyMobile(event.matches));
  touchMq?.addEventListener("change", (event) => setIsTouchDevice(event.matches));

  window.addEventListener("resize", syncAppHeight, { passive: true });
  window.addEventListener("orientationchange", syncAppHeight, { passive: true });
  window.visualViewport?.addEventListener("resize", syncAppHeight, { passive: true });
  window.visualViewport?.addEventListener("scroll", syncAppHeight, { passive: true });

  window.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && mobileNavOpen()) {
      setMobileNavOpenRaw(false);
    }
  });
}
