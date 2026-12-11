import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { createSignal, onCleanup, onSettled, Show } from "solid-js";
import { Portal, type JSX } from "@solidjs/web";
import { isMobileViewport, mobileNavOpen, toggleMobileNav } from "../responsive";
import { isSidebarCollapsed } from "../sidebarLayout";
import { disconnectStarlink, starlinkStatus } from "../starlink/bridge";
import { IconMenu, IconPlus, IconX } from "./icons";

const appWindow = getCurrentWindow();

// Portal 挂载点用 ref 信号而非 getElementById：首次渲染时标题栏尚未接入文档，按 id 查询会落空。
const [titlebarSide, setTitlebarSide] = createSignal<HTMLElement>();
const [titlebarTabs, setTitlebarTabs] = createSignal<HTMLElement>();
const [titlebarView, setTitlebarView] = createSignal<HTMLElement>();
let titlebarHost: HTMLDivElement | undefined;
let titlebarRevision = 0;
export { titlebarSide, titlebarTabs, titlebarView };

/** 各页面迁移原有顶栏到主标题栏。 */
export function TitleBarPortal(props: { children: JSX.Element }) {
  const revision = ++titlebarRevision;
  let staging: HTMLDivElement | undefined;
  onSettled(() => {
    const host = titlebarHost;
    if (!host) return;
    // 新页头先在下屏暂存区渲染，等到真实 DOM 存在才替换旧页头，切页不再闪空白。
    const prepared = staging;
    if (!prepared?.firstElementChild) return;
    let moved: ChildNode[] = [];
    const commit = () => {
      if (revision !== titlebarRevision || !prepared.firstElementChild) return;
      moved = Array.from(prepared.childNodes);
      host.replaceChildren(...moved);
    };
    // 页面卸载后页头已被搬进标题栏，Portal 清理管不到；不清掉会残留到没有页头的页面（如新建会话），连带展开的弹层。
    if (document.fonts.status === "loaded") commit();
    else void document.fonts.ready.then(commit);
    return () => moved.forEach(node => { if (node.parentNode === host) node.remove(); });
  });
  onCleanup(() => { staging = undefined; });
  return <Show when={titlebarView()} fallback={props.children}>
    {view => <Portal mount={view()}><div ref={staging}>{props.children}</div></Portal>}
  </Show>;
}

/** 自定义标题栏：左列承接侧栏品牌行（Sidebar Portal），右侧承接当前会话头部（ChatView Portal）。 */
export function TitleBar(props: {
  onOpenStarlinkSettings?: () => void;
  mobileTitle?: string;
  onMobileNewSession?: () => void;
}) {
  const [maximized, setMaximized] = createSignal(false);
  const isWebShell = () => typeof document !== "undefined" && document.documentElement.dataset.web === "1";

  onSettled(() => {
    if (isWebShell()) return;
    let active = true;
    const syncMaximized = () => {
      void appWindow.isMaximized().then(value => {
        if (active) setMaximized(value);
      }).catch(() => {});
    };
    syncMaximized();
    const unlisten = appWindow.onResized(syncMaximized);
    return () => {
      active = false;
      void unlisten.then(remove => remove());
    };
  });

  const toggleMaximize = async () => {
    if (isWebShell()) return;
    await appWindow.toggleMaximize();
    setMaximized(await appWindow.isMaximized());
  };
  const startDragging = async () => {
    if (isWebShell()) return;
    try {
      await invoke<void>("start_window_drag");
    } catch {
      await appWindow.startDragging();
    }
  };
  const isInteractive = (target: EventTarget | null) =>
    target instanceof Element && !!target.closest('button, input, textarea, select, a, summary, label, [role="button"], [contenteditable="true"]');
  // 按下后真正移动超过阈值才开始原生拖动：按下就拖会进入系统移动循环、吞掉鼠标抬起，双击就识别不到了；
  // 同时过滤 WebView2 聚焦/重排时的 0px 合成 mousemove 与点击微抖动，避免过早消耗待拖动状态。
  const DRAG_THRESHOLD_PX = 3;
  let dragOrigin: { x: number; y: number } | null = null;
  const handleDown = (event: MouseEvent) => {
    if (isWebShell() || isMobileViewport()) return;
    if (event.button !== 0 || isInteractive(event.target)) return;
    // 捕获阶段统一接管标题/目录/空白，避免文字选择与局部处理器抢先。
    event.preventDefault();
    event.stopPropagation();
    dragOrigin = { x: event.clientX, y: event.clientY };
  };
  const handleMove = (event: MouseEvent) => {
    if (!dragOrigin) return;
    const dx = event.clientX - dragOrigin.x;
    const dy = event.clientY - dragOrigin.y;
    if (dx === 0 && dy === 0) return;
    if (!(event.buttons & 1)) {
      dragOrigin = null;
      return;
    }
    if (dx * dx + dy * dy < DRAG_THRESHOLD_PX * DRAG_THRESHOLD_PX) return;
    dragOrigin = null;
    void startDragging();
  };
  const handleUp = () => { dragOrigin = null; };
  const handleDoubleClick = (event: MouseEvent) => {
    if (isWebShell() || isMobileViewport()) return;
    if (event.button !== 0 || isInteractive(event.target)) return;
    if (event.target instanceof Element && event.target.closest(".chat-title")) return;
    void toggleMaximize();
  };
  let titlebarElement: HTMLElement | undefined;
  onSettled(() => {
    if (isWebShell()) return;
    titlebarElement?.addEventListener("mousedown", handleDown, true);
    // 第一次移动可能已经离开标题栏，仍应把这次手势交给原生拖动。
    window.addEventListener("mousemove", handleMove, true);
    titlebarElement?.addEventListener("dblclick", handleDoubleClick);
    window.addEventListener("mouseup", handleUp, true);
    window.addEventListener("pointerup", handleUp, true);
    window.addEventListener("pointercancel", handleUp, true);
    window.addEventListener("blur", handleUp);
    return () => {
      titlebarElement?.removeEventListener("mousedown", handleDown, true);
      window.removeEventListener("mousemove", handleMove, true);
      titlebarElement?.removeEventListener("dblclick", handleDoubleClick);
      window.removeEventListener("mouseup", handleUp, true);
      window.removeEventListener("pointerup", handleUp, true);
      window.removeEventListener("pointercancel", handleUp, true);
      window.removeEventListener("blur", handleUp);
    };
  });

  return (
    <header
      ref={titlebarElement}
      class="window-titlebar"
    >
      <Show when={isMobileViewport()}>
        <button
          type="button"
          class="mobile-nav-btn"
          title={mobileNavOpen() ? "关闭导航栏" : "打开导航栏"}
          aria-label={mobileNavOpen() ? "关闭导航栏" : "打开导航栏"}
          aria-controls="main-sidebar"
          aria-expanded={mobileNavOpen() ? "true" : "false"}
          onClick={toggleMobileNav}
        >
          <IconMenu size={19} />
        </button>
      </Show>
      <div ref={setTitlebarSide} class={["titlebar-side", { collapsed: isSidebarCollapsed() }]} />
      <div class="titlebar-main">
        <div ref={setTitlebarTabs} class="titlebar-tabs" />
        <Show when={isMobileViewport() && props.mobileTitle}>
          <span class="mobile-titlebar-label">{props.mobileTitle}</span>
        </Show>
        <div ref={titlebarHost} class="titlebar-view" />
        <div ref={setTitlebarView} class="titlebar-staging" aria-hidden="true" inert />
        <Show when={isMobileViewport() && props.mobileTitle && props.onMobileNewSession}>
          <button
            type="button"
            class="mobile-new-btn"
            title="新对话"
            aria-label="新对话"
            onClick={() => props.onMobileNewSession?.()}
          >
            <IconPlus size={18} />
          </button>
        </Show>
        {/* Starlink 激活时：一眼看出「现在操作的是别人的电脑」，并且随时能断开回本机。 */}
        <Show when={starlinkStatus().active}>
          <button
            type="button"
            class="starlink-pill"
            title={`Starlink 已连接 ${starlinkStatus().hostName || starlinkStatus().targetId}（${starlinkStatus().server}）\n点击打开 Starlink 设置`}
            onClick={() => props.onOpenStarlinkSettings?.()}
          >
            <span class={`starlink-dot ${starlinkStatus().state}`} aria-hidden="true" />
            <span class="starlink-pill-label">
              Starlink · {starlinkStatus().hostName || "目标机"}
            </span>
          </button>
          <button
            type="button"
            class="starlink-pill-off"
            title="断开 Starlink，返回本机"
            onClick={() => void disconnectStarlink().catch(() => {})}
          >
            断开
          </button>
        </Show>
        <div class="titlebar-window-controls">
          <button type="button" class="titlebar-window-btn" title="最小化" aria-label="最小化" onClick={() => void appWindow.minimize()}>
            <svg viewBox="0 0 12 12" width="11" height="11" aria-hidden="true"><path d="M1.5 6h9" /></svg>
          </button>
          <button
            type="button"
            class="titlebar-window-btn"
            title={maximized() ? "还原" : "最大化"}
            aria-label={maximized() ? "还原" : "最大化"}
            onClick={() => void toggleMaximize()}
          >
            <svg viewBox="0 0 12 12" width="11" height="11" aria-hidden="true">
              <Show when={maximized()} fallback={<rect x="1.5" y="1.5" width="9" height="9" />}>
                <path d="M3.5 3.5V1.5h7v7h-2M1.5 3.5h7v7h-7z" />
              </Show>
            </svg>
          </button>
          <button type="button" class="titlebar-window-btn close" title="关闭" aria-label="关闭" onClick={() => void appWindow.close()}>
            <IconX size={12} />
          </button>
        </div>
      </div>
    </header>
  );
}
