import { listen } from "@tauri-apps/api/event";
import { For, createSignal, onCleanup, onSettled, Show } from "solid-js";
import { api } from "../ipc";
import { showToast } from "../store";
import type { HeadlessBrowserView } from "../types";
import { IconBrowser, IconRefresh } from "./icons";
import "./WorkspaceBrowser.css";

const FALLBACK_POLL_MS = 2500;
const IDLE_POLL_MS = 10000;
const LIVE_STREAM_FRESH_MS = 8000;
const MIN_ZOOM = 0.1;
const MAX_ZOOM = 8;

/** 侧栏「浏览器」页：本会话自己的标签 + CDP Screencast 实时推帧（可观看虚拟鼠标指针平滑移动与点击），可拖动平移、滚轮缩放。 */
export default function WorkspaceBrowser(props: { threadId: string }) {
  const [view, setView] = createSignal<HeadlessBrowserView | null>(null);
  const [liveFrame, setLiveFrame] = createSignal<{ tabTag: string; image: string } | null>(null);
  // 用户点选的标签；null = 跟随浏览器当前标签，agent 新开的页会直接显示。
  const [picked, setPicked] = createSignal<string | null>(null);
  const [error, setError] = createSignal("");
  const [zoom, setZoom] = createSignal(1);
  const [offset, setOffset] = createSignal({ x: 0, y: 0 });
  const [dragging, setDragging] = createSignal(false);
  const [opening, setOpening] = createSignal(false);
  let stage: HTMLDivElement | undefined;
  let picture: HTMLImageElement | undefined;
  // 已按宽度自适应过的画面（标签 + 像素尺寸）；之后保留用户自己的缩放。
  let fitted = "";
  let tabSignature = "";
  let timer = 0;
  let disposed = false;
  let busy = false;
  let lastLiveFrameAt = 0;

  const tabs = () => view()?.tabs ?? [];
  const tabTag = () => view()?.tabTag ?? null;
  // 无头浏览器只在 AI 真正调浏览器工具时启动；面板自己不开进程。
  const running = () => view()?.running === true;
  const activeImage = () => {
    const tag = tabTag();
    const live = liveFrame();
    if (tag && live && live.tabTag === tag) return live.image;
    return view()?.image ?? null;
  };

  const nextPollDelay = () => {
    if (document.hidden) return IDLE_POLL_MS;
    // Live screencast is pushing frames directly; avoid redundant 2.5s full-frame IPC pulls.
    if (Date.now() - lastLiveFrameAt < LIVE_STREAM_FRESH_MS) return IDLE_POLL_MS;
    return running() ? FALLBACK_POLL_MS : IDLE_POLL_MS;
  };

  const schedulePoll = (delay = nextPollDelay()) => {
    if (disposed) return;
    window.clearTimeout(timer);
    timer = window.setTimeout(() => {
      if (disposed) return;
      if (document.hidden || (running() && Date.now() - lastLiveFrameAt < LIVE_STREAM_FRESH_MS)) {
        schedulePoll(IDLE_POLL_MS);
        return;
      }
      void poll();
    }, delay);
  };

  const poll = async () => {
    if (busy || disposed) return;
    busy = true;
    try {
      const next = await api.headlessBrowserView(props.threadId, picked());
      if (disposed) return;
      setView(next);
      setError(next.error ?? "");
      // 标签被关掉或标签集合变了（agent 开了新页）就回到跟随当前标签，画面不卡在旧页上。
      const list = next.tabs ?? [];
      const signature = list.map(tab => tab.tag).join(",");
      if (signature !== tabSignature || (picked() && !list.some(tab => tab.tag === picked()))) setPicked(null);
      tabSignature = signature;
    } catch (reason) {
      if (!disposed) setError(String(reason));
    } finally {
      busy = false;
      schedulePoll();
    }
  };
  const refresh = () => {
    // 正在请求时不要清掉定时器：让它自然结束后自己安排下一帧，否则轮询会停。
    if (busy) return;
    window.clearTimeout(timer);
    void poll();
  };
  let unlistenFrame: (() => void) | null = null;
  const onVisibilityChange = () => {
    if (!document.hidden && !disposed) refresh();
  };
  onSettled(() => {
    void poll();
    document.addEventListener("visibilitychange", onVisibilityChange);
    void listen<{ threadId?: string | null; tabTag: string; image: string }>("headless:frame", (e) => {
      if (disposed) return;
      const p = e.payload;
      if (!p?.tabTag || !p?.image) return;
      if (p.threadId && p.threadId !== props.threadId) return;
      lastLiveFrameAt = Date.now();
      setLiveFrame({ tabTag: p.tabTag, image: p.image });
      // New tab or cold state observed via live stream: sync tab list metadata once.
      if (!running() || (picked() === null && tabTag() !== p.tabTag)) {
        refresh();
      }
    }).then((fn) => {
      if (disposed) fn();
      else unlistenFrame = fn;
    });
  });
  onCleanup(() => {
    disposed = true;
    window.clearTimeout(timer);
    document.removeEventListener("visibilitychange", onVisibilityChange);
    unlistenFrame?.();
  });

  const fit = () => {
    if (!picture || !stage) return;
    const key = `${tabTag()}:${picture.naturalWidth}x${picture.naturalHeight}`;
    if (fitted === key) return;
    fitted = key;
    const width = Math.max(1, stage.clientWidth - 8);
    setZoom(picture.naturalWidth > 0 ? Math.min(1, Math.max(MIN_ZOOM, width / picture.naturalWidth)) : 1);
    setOffset({ x: 0, y: 0 });
  };

  // 滚轮缩放以指针位置为锚点；wheel 必须非 passive 才能阻止面板一起滚动。
  const onWheel = (event: WheelEvent) => {
    if (!stage) return;
    event.preventDefault();
    const rect = stage.getBoundingClientRect();
    const px = event.clientX - rect.left;
    const py = event.clientY - rect.top;
    const before = zoom();
    const next = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, before * Math.exp(-event.deltaY / 320)));
    const ratio = next / before;
    const current = offset();
    setOffset({ x: px - (px - current.x) * ratio, y: py - (py - current.y) * ratio });
    setZoom(next);
  };
  onSettled(() => stage?.addEventListener("wheel", onWheel, { passive: false }));
  onCleanup(() => stage?.removeEventListener("wheel", onWheel));

  let drag: { sx: number; sy: number; ox: number; oy: number } | null = null;
  const onPointerDown = (event: PointerEvent) => {
    if (event.button !== 0) return;
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    const current = offset();
    drag = { sx: event.clientX, sy: event.clientY, ox: current.x, oy: current.y };
    setDragging(true);
  };
  const onPointerMove = (event: PointerEvent) => {
    if (!drag) return;
    setOffset({ x: drag.ox + event.clientX - drag.sx, y: drag.oy + event.clientY - drag.sy });
  };
  const onPointerUp = (event: PointerEvent) => {
    if (!drag) return;
    (event.currentTarget as HTMLElement).releasePointerCapture?.(event.pointerId);
    drag = null;
    setDragging(false);
  };

  const select = (tag: string) => {
    if (tag === tabTag()) return;
    setPicked(tag);
    fitted = "";
    refresh();
  };

  const openInChrome = async () => {
    const tag = tabTag();
    if (!tag || opening()) return;
    setOpening(true);
    try {
      const result = await api.headlessBrowserOpen(tag);
      const detail = result.warnings.length
        ? result.warnings[0]
        : `同步 ${result.cookies} 个 cookie、${result.localStorage} 条 localStorage`;
      showToast(result.tabTag ? `已在 Chrome 打开：${detail}` : `真实浏览器没有打开新标签：${detail}`);
    } catch (reason) {
      showToast(`打开到真实浏览器失败：${reason}`);
    } finally {
      setOpening(false);
    }
  };

  return (
    <div class="browser-view">
      <div class="workspace-toolbar browser-tabbar">
        <Show when={tabs().length > 1}>
          <div class="browser-tab-list" role="tablist" aria-label="无头浏览器标签">
            <For each={tabs()}>
              {(tab) => (
                <button
                  role="tab"
                  aria-selected={tab.tag === tabTag() ? "true" : "false"}
                  class={{ "browser-tab": true, active: tab.tag === tabTag() }}
                  title={tab.url || tab.tag}
                  onClick={() => select(tab.tag)}
                >
                  {tab.title || tab.url || tab.tag}
                </button>
              )}
            </For>
          </div>
        </Show>
        <button
          aria-label="在真实浏览器打开"
          title="在真实 Chrome 打开并回写登录态"
          disabled={!tabTag() || opening()}
          onClick={() => void openInChrome()}
        >
          <IconBrowser size={14} />
        </button>
        <button aria-label="刷新画面" title="立即刷新画面" onClick={refresh}>
          <IconRefresh size={14} />
        </button>
      </div>
      <div
        ref={stage}
        class={["browser-stage", { "is-dragging": dragging() }]}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerUp}
      >
        <Show
          when={activeImage()}
          fallback={
            <div class="browser-hint">
              {view() === null
                ? "正在连接无头浏览器…"
                : !running()
                  ? "无头浏览器未启动：AI 第一次调用浏览器工具时自动打开，这里会实时同步画面与指针"
                  : error() || view()?.imageError || (tabs().length === 0 ? "本会话还没有打开过页面：让 AI 用 browser_tabs 打开后这里会实时同步画面" : "等待画面…")}
            </div>
          }
        >
          {(image) => (
            <img
              ref={picture}
              src={image()}
              alt={view()?.title ?? "无头浏览器"}
              draggable={false}
              style={{ transform: `translate(${offset().x}px, ${offset().y}px) scale(${zoom()})` }}
              onLoad={fit}
            />
          )}
        </Show>
      </div>
      <div class="browser-status" title={view()?.notice ?? ""}>
        {view()?.notice
          ?? (!running()
            ? "无头浏览器未启动"
            : `${view()?.url ?? ""}${view()?.loading ? " · 加载中" : ""}`)}
      </div>
    </div>
  );
}
