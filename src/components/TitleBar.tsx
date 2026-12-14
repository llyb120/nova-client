import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { createSignal, onCleanup, onSettled, Show } from "solid-js";
import { Portal, type JSX } from "@solidjs/web";
import { disconnectStarlink, starlinkStatus } from "../starlink/bridge";
import { IconX } from "./icons";

const appWindow = getCurrentWindow();

// Portal 挂载点用 ref 信号而非 getElementById：首次渲染时标题栏尚未接入文档，按 id 查询会落空。
const [titlebarSide, setTitlebarSide] = createSignal<HTMLElement>();
const [titlebarTabs, setTitlebarTabs] = createSignal<HTMLElement>();
const [titlebarView, setTitlebarView] = createSignal<HTMLElement>();
let titlebarHost: HTMLDivElement | undefined;
let titlebarRevision = 0;
export { titlebarSide, titlebarTabs, titlebarView };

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

/** 自定义标题栏：左列 52px 与左侧图标轨道对齐承接 Nova 图标，主区完整交给 Chrome 风格会话标签页。 */
export function TitleBar(props: { onOpenStarlinkSettings?: () => void; tabs?: JSX.Element }) {
  const [maximized, setMaximized] = createSignal(false);

  onSettled(() => {
    let active = true;
    let syncTimer: number | undefined;
    const syncMaximized = () => {
      void appWindow.isMaximized().then((value) => {
        if (active && value !== maximized()) setMaximized(value);
      }).catch(() => {});
    };
    const scheduleMaximizedSync = () => {
      if (syncTimer !== undefined) window.clearTimeout(syncTimer);
      // 拖动调整窗口时防抖读取最大化状态，避免每像素触发原生 IPC 桥接。
      syncTimer = window.setTimeout(() => {
        syncTimer = undefined;
        syncMaximized();
      }, 160);
    };
    syncMaximized();
    const unlisten = appWindow.onResized(scheduleMaximizedSync);
    return () => {
      active = false;
      if (syncTimer !== undefined) window.clearTimeout(syncTimer);
      void unlisten.then((remove) => remove());
    };
  });

  const minimizeWindow = async () => {
    try {
      await invoke<void>("minimize_window");
      return;
    } catch {
      // 非桌面或降级环境回落到 Tauri 默认接口
    }
    await appWindow.minimize();
  };
  const toggleMaximize = async () => {
    try {
      const next = await invoke<boolean>("toggle_window_maximize");
      if (typeof next === "boolean") {
        setMaximized(next);
        return;
      }
    } catch {
      // 非桌面或降级环境回落到 Tauri 默认接口
    }
    await appWindow.toggleMaximize();
    setMaximized(await appWindow.isMaximized());
  };
  const startDragging = async () => {
    try {
      await invoke<void>("start_window_drag");
    } catch {
      await appWindow.startDragging();
    }
  };
  const isInteractive = (target: EventTarget | null) =>
    target instanceof Element &&
    !!target.closest(
      'button, input, textarea, select, a, summary, label, [role="button"], [role="tab"], [draggable="true"], [contenteditable="true"], .session-tab, .ctx-menu, .all-tabs-popover, .relay-pop',
    );
  const DRAG_THRESHOLD_PX = 3;
  let dragOrigin: { x: number; y: number } | null = null;
  const handleDown = (event: MouseEvent) => {
    if (event.button !== 0 || isInteractive(event.target)) return;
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
    if (event.button !== 0 || isInteractive(event.target)) return;
    if (event.target instanceof Element && event.target.closest(".chat-title")) return;
    void toggleMaximize();
  };
  let titlebarElement: HTMLElement | undefined;
  onSettled(() => {
    titlebarElement?.addEventListener("mousedown", handleDown, true);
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
    <header ref={titlebarElement} class="window-titlebar">
      <div ref={setTitlebarSide} class="titlebar-side rail-aligned" />
      <div class="titlebar-main">
        <div ref={setTitlebarTabs} class="titlebar-tabs">{props.tabs}</div>
        <div ref={titlebarHost} class="titlebar-view" />
        <div ref={setTitlebarView} class="titlebar-staging" aria-hidden="true" inert />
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
          <button
            type="button"
            class="titlebar-window-btn close"
            title="关闭"
            aria-label="关闭"
            onClick={() => void appWindow.close()}
          >
            <IconX size={12} />
          </button>
        </div>
      </div>
    </header>
  );
}
