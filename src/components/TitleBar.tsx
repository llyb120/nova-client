import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { createSignal, onCleanup, onSettled, Show } from "solid-js";
import { Portal, type JSX } from "@solidjs/web";
import { disconnectStarlink, starlinkStatus } from "../starlink/bridge";
import { isWebStarlinkMode } from "../starlink/env";
import { IconX } from "./icons";

const appWindow = getCurrentWindow();

// Portal 挂载点用 ref 信号而非 getElementById：首次渲染时标题栏尚未接入文档，按 id 查询会落空。
const [titlebarSide, setTitlebarSide] = createSignal<HTMLElement>();
const [titlebarTabs, setTitlebarTabs] = createSignal<HTMLElement>();
const [titlebarView, setTitlebarView] = createSignal<HTMLElement>();
let titlebarHost: HTMLDivElement | undefined;
let titlebarRevision = 0;
export { titlebarSide, setTitlebarSide, titlebarTabs, titlebarView };

const [windowMaximized, setWindowMaximized] = createSignal(false);
let maximizedWatchRefs = 0;
let maximizedUnlisten: (() => void) | undefined;

function ensureMaximizedSync(): () => void {
  maximizedWatchRefs += 1;
  if (maximizedWatchRefs === 1) {
    let active = true;
    let syncTimer: number | undefined;
    const syncMaximized = () => {
      void appWindow.isMaximized().then((value) => {
        if (active && value !== windowMaximized()) setWindowMaximized(value);
      }).catch(() => {});
    };
    const scheduleMaximizedSync = () => {
      if (syncTimer !== undefined) window.clearTimeout(syncTimer);
      syncTimer = window.setTimeout(() => {
        syncTimer = undefined;
        syncMaximized();
      }, 160);
    };
    syncMaximized();
    const unlistenPromise = appWindow.onResized(scheduleMaximizedSync);
    maximizedUnlisten = () => {
      active = false;
      if (syncTimer !== undefined) window.clearTimeout(syncTimer);
      void unlistenPromise.then((remove) => remove());
    };
  }
  return () => {
    maximizedWatchRefs -= 1;
    if (maximizedWatchRefs <= 0) {
      maximizedWatchRefs = 0;
      maximizedUnlisten?.();
      maximizedUnlisten = undefined;
    }
  };
}

export async function minimizeWindow(): Promise<void> {
  try {
    await invoke<void>("minimize_window");
    return;
  } catch {
    // 非桌面或降级环境回落到 Tauri 默认接口
  }
  await appWindow.minimize();
}

export async function toggleWindowMaximize(): Promise<void> {
  try {
    const next = await invoke<boolean>("toggle_window_maximize");
    if (typeof next === "boolean") {
      setWindowMaximized(next);
      return;
    }
  } catch {
    // 非桌面或降级环境回落到 Tauri 默认接口
  }
  await appWindow.toggleMaximize();
  setWindowMaximized(await appWindow.isMaximized());
}

export async function startWindowDragging(): Promise<void> {
  try {
    await invoke<void>("start_window_drag");
  } catch {
    await appWindow.startDragging();
  }
}

export async function closeWindow(): Promise<void> {
  await appWindow.close();
}

const INTERACTIVE_TITLEBAR_SELECTOR =
  'button, input, textarea, select, a, summary, label, [role="button"], [role="tab"], [draggable="true"], [contenteditable="true"], .session-tab, .chrome-tab-group-pill, .ctx-menu, .all-tabs-popover, .relay-pop, .pane-column-resizer';

function isInteractiveTarget(target: EventTarget | null): boolean {
  return target instanceof Element && !!target.closest(INTERACTIVE_TITLEBAR_SELECTOR);
}

/**
 * 为任意 44px 顶栏区域（左侧 52px 品牌格、每个分屏列 TitleBar、右侧全局侧栏顶栏）挂载原生窗口拖动与双击最大化。
 */
export function useWindowDragRegion(getEl: () => HTMLElement | undefined): void {
  if (isWebStarlinkMode()) return;
  const DRAG_THRESHOLD_PX = 3;
  let dragOrigin: { x: number; y: number } | null = null;

  const handleDown = (event: MouseEvent) => {
    if (event.button !== 0 || isInteractiveTarget(event.target)) return;
    event.preventDefault();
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
    void startWindowDragging();
  };
  const handleUp = () => { dragOrigin = null; };
  const handleDoubleClick = (event: MouseEvent) => {
    if (event.button !== 0 || isInteractiveTarget(event.target)) return;
    if (event.target instanceof Element && event.target.closest(".chat-title")) return;
    void toggleWindowMaximize();
  };

  onSettled(() => {
    const el = getEl();
    if (!el) return;
    el.addEventListener("mousedown", handleDown, true);
    window.addEventListener("mousemove", handleMove, true);
    el.addEventListener("dblclick", handleDoubleClick);
    window.addEventListener("mouseup", handleUp, true);
    window.addEventListener("pointerup", handleUp, true);
    window.addEventListener("pointercancel", handleUp, true);
    window.addEventListener("blur", handleUp);
    return () => {
      el.removeEventListener("mousedown", handleDown, true);
      window.removeEventListener("mousemove", handleMove, true);
      el.removeEventListener("dblclick", handleDoubleClick);
      window.removeEventListener("mouseup", handleUp, true);
      window.removeEventListener("pointerup", handleUp, true);
      window.removeEventListener("pointercancel", handleUp, true);
      window.removeEventListener("blur", handleUp);
    };
  });
}

/** 窗口级右上角控制区（Starlink 胶囊 + 最小化/最大化/关闭）。挂载于最右分屏顶栏或展开的全局右侧栏顶栏。 */
export function WindowControls(props: { onOpenStarlinkSettings?: () => void }) {
  if (!isWebStarlinkMode()) onSettled(() => ensureMaximizedSync());
  return (
    <>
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
          title={isWebStarlinkMode() ? "断开 Starlink" : "断开 Starlink，返回本机"}
          onClick={() => void disconnectStarlink().catch(() => {})}
        >
          断开
        </button>
      </Show>
      <div class="titlebar-window-controls">
        <button
          type="button"
          class="titlebar-window-btn"
          title="最小化"
          aria-label="最小化"
          onClick={() => void minimizeWindow()}
        >
          <svg viewBox="0 0 12 12" width="11" height="11" aria-hidden="true"><path d="M1.5 6h9" /></svg>
        </button>
        <button
          type="button"
          class="titlebar-window-btn"
          title={windowMaximized() ? "还原" : "最大化"}
          aria-label={windowMaximized() ? "还原" : "最大化"}
          onClick={() => void toggleWindowMaximize()}
        >
          <svg viewBox="0 0 12 12" width="11" height="11" aria-hidden="true">
            <Show when={windowMaximized()} fallback={<rect x="1.5" y="1.5" width="9" height="9" />}>
              <path d="M3.5 3.5V1.5h7v7h-2M1.5 3.5h7v7h-7z" />
            </Show>
          </svg>
        </button>
        <button
          type="button"
          class="titlebar-window-btn close"
          title="关闭"
          aria-label="关闭"
          onClick={() => void closeWindow()}
        >
          <IconX size={12} />
        </button>
      </div>
    </>
  );
}

/** 各页面迁移原有顶栏到主标题栏（inline 时保留在页面自身内渲染）。 */
export function TitleBarPortal(props: { children: JSX.Element; inline?: boolean }) {
  const revision = ++titlebarRevision;
  let staging: HTMLDivElement | undefined;
  onSettled(() => {
    const host = titlebarHost;
    if (!host) return;
    const prepared = staging;
    if (!prepared?.firstElementChild) return;
    let moved: ChildNode[] = [];
    const commit = () => {
      if (revision !== titlebarRevision || !prepared.firstElementChild) return;
      moved = Array.from(prepared.childNodes);
      host.replaceChildren(...moved);
    };
    if (document.fonts.status === "loaded") commit();
    else void document.fonts.ready.then(commit);
    return () => moved.forEach((node) => { if (node.parentNode === host) node.remove(); });
  });
  onCleanup(() => { staging = undefined; });
  return (
    <Show when={!props.inline && titlebarView()} fallback={props.children}>
      {(view) => <Portal mount={view()}><div ref={staging}>{props.children}</div></Portal>}
    </Show>
  );
}

/** 兼容入口：单列自定义标题栏（非分屏独立视图复用）。 */
export function TitleBar(props: { onOpenStarlinkSettings?: () => void; tabs?: JSX.Element }) {
  let titlebarElement: HTMLElement | undefined;
  useWindowDragRegion(() => titlebarElement);

  return (
    <header ref={titlebarElement} class="window-titlebar">
      <div ref={setTitlebarSide} class="titlebar-side rail-aligned" />
      <div class="titlebar-main">
        <div ref={setTitlebarTabs} class="titlebar-tabs">{props.tabs}</div>
        <div ref={titlebarHost} class="titlebar-view" />
        <div ref={setTitlebarView} class="titlebar-staging" aria-hidden="true" inert />
        <WindowControls onOpenStarlinkSettings={props.onOpenStarlinkSettings} />
      </div>
    </header>
  );
}
