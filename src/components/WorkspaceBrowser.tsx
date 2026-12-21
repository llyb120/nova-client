import { listen } from "@tauri-apps/api/event";
import { For, createMemo, createSignal, onCleanup, onSettled, Show } from "solid-js";
import { api } from "../ipc";
import { isMobileViewport, watchMobileTab } from "../responsive";
import { showToast } from "../store";
import type { HeadlessBrowserAction, HeadlessBrowserView } from "../types";
import { IconBrowser, IconRefresh } from "./icons";
import "./WorkspaceBrowser.css";

const FALLBACK_POLL_MS = 2500;
const IDLE_POLL_MS = 10000;
/** 页面可见且无头在跑时，即使 screencast 正在推帧也要按期续命（后端 20s 才停）。 */
const HEARTBEAT_POLL_MS = 6000;
const LIVE_STREAM_FRESH_MS = 8000;
const MIN_ZOOM = 0.1;
const MAX_ZOOM = 8;
/** 手动操作队列上限：Starlink 延迟下也不至于无限堆积。 */
const MAX_QUEUE = 32;
const DRAG_THRESHOLD_PX = 6;
const POINTER_MOVE_THROTTLE_MS = 50;

type Point = { x: number; y: number };

/** 侧栏「浏览器」页：本会话自己的标签 + Screencast 实时推帧，可「开始操作」直接点选/拖动/输入网页。 */
export default function WorkspaceBrowser(props: { threadId: string }) {
  const [view, setView] = createSignal<HeadlessBrowserView | null>(null);
  const [liveFrame, setLiveFrame] = createSignal<{ tabTag: string; image: string } | null>(null);
  // 用户点选的标签；null = 跟随浏览器当前标签，agent 新开的页会直接显示。
  const [picked, setPicked] = createSignal<string | null>(null);
  const [error, setError] = createSignal("");
  const [zoom, setZoom] = createSignal(1);
  const [offset, setOffset] = createSignal<Point>({ x: 0, y: 0 });
  const [dragging, setDragging] = createSignal(false);
  const [opening, setOpening] = createSignal(false);
  const [switchedRealTag, setSwitchedRealTag] = createSignal<string | null>(null);
  const [creatingTab, setCreatingTab] = createSignal(false);
  // 手动接管：operating 期间画布把指针/键盘事件直接送给页面。
  const [operating, setOperating] = createSignal(false);
  const [syncPending, setSyncPending] = createSignal(0);
  const [typedText, setTypedText] = createSignal("");
  const [address, setAddress] = createSignal("");
  let addressEditing = false;
  let stage: HTMLDivElement | undefined;
  let picture: HTMLImageElement | undefined;
  // 已按宽度自适应过的画面（标签 + 像素尺寸）；之后保留用户自己的缩放。
  let fitted = "";
  let tabStrip!: HTMLDivElement;
  let selectionRevision = 0;
  let tabSignature = "";
  const typedByTab = new Map<string, string>();
  let timer = 0;
  let disposed = false;
  let busy = false;
  let lastLiveFrameAt = 0;

  const switching = () => !!picked() && picked() !== tabTag();
  const tabs = () => view()?.tabs ?? [];
  const tabTag = () => view()?.tabTag ?? null;
  watchMobileTab(() => tabStrip, ".browser-tab-wrap.active", () => `${tabs().length}:${tabTag()}`);
  // 无头浏览器只在 AI 真正调浏览器工具时启动；手动新建标签页也能拉起。
  const running = () => view()?.running === true;
  const activeImage = () => {
    const tag = tabTag();
    const live = liveFrame();
    if (tag && live && live.tabTag === tag) return live.image;
    return view()?.image ?? null;
  };
  /** 换算基准：后端报的视口尺寸优先，其次图片像素，最后退回窗口常量。 */
  const viewport = () => {
    const width = view()?.viewportWidth || 0;
    const height = view()?.viewportHeight || 0;
    if (width > 0 && height > 0) return { width, height };
    const natural = picture?.naturalWidth || 0;
    const naturalHeight = picture?.naturalHeight || 0;
    if (natural > 0 && naturalHeight > 0) return { width: natural, height: naturalHeight };
    return { width: 1500, height: 760 };
  };

  const nextPollDelay = () => {
    if (document.hidden) return IDLE_POLL_MS;
    // 没人看时降频；有人在看就按期心跳（即使 screencast 正在推帧），否则后端会停掉推流。
    if (!running()) return IDLE_POLL_MS;
    return HEARTBEAT_POLL_MS;
  };

  const schedulePoll = (delay = nextPollDelay()) => {
    if (disposed) return;
    window.clearTimeout(timer);
    timer = window.setTimeout(() => {
      if (disposed) return;
      if (document.hidden) {
        schedulePoll(IDLE_POLL_MS);
        return;
      }
      void poll();
    }, delay);
  };

  const poll = async () => {
    if (busy || disposed) return;
    busy = true;
    const revision = selectionRevision;
    try {
      const prevTag = tabTag();
      const next = await api.headlessBrowserView(props.threadId, picked());
      if (disposed || revision !== selectionRevision) return;
      if (prevTag !== next.tabTag) {
        if (operating()) leaveOperating();
        if (prevTag && typedText()) typedByTab.set(prevTag, typedText());
        else if (prevTag) typedByTab.delete(prevTag);
        setTypedText(next.tabTag ? typedByTab.get(next.tabTag) ?? "" : "");
        addressEditing = false;
      }
      setView(next);
      if (next.running === false) setLiveFrame(null);
      setError(next.error ?? "");
      if (!addressEditing) setAddress(next.url ?? "");
      const list = next.tabs ?? [];
      const signature = list.map(tab => tab.tag).join(",");
      // 宽屏保留原来的跟随行为，手机手动选择后仅在该页关闭时回到跟随。
      if ((!isMobileViewport() && signature !== tabSignature) || (picked() && !list.some(tab => tab.tag === picked()))) setPicked(null);
      tabSignature = signature;
      for (const tag of typedByTab.keys()) {
        if (!list.some(tab => tab.tag === tag)) typedByTab.delete(tag);
      }
    } catch (reason) {
      if (!disposed && revision === selectionRevision) setError(String(reason));
    } finally {
      busy = false;
      // 在途请求对应旧选项时，立即补取最后一次选择，不能等下一次心跳。
      schedulePoll(revision !== selectionRevision ? 0 : nextPollDelay());
    }
  };
  const refresh = () => {
    // 正在请求时不要清掉定时器：让它自然结束后自己安排下一帧，否则轮询会停。
    if (busy) return;
    window.clearTimeout(timer);
    void poll();
  };

  // ---------------------------------------------------------------- 手动操作队列

  /**
   * 串行 FIFO 队列：Starlink 延迟下也必须严格按序执行——`pointer down → move → up`
   * 一旦被插队就会变成 move 先到、页面完全收不到拖拽。
   * move 只与紧邻队尾的 move 合并坐标，不抢到前面的动作之前。
   */
  const queue: { tag: string; action: HeadlessBrowserAction }[] = [];
  let pumping = false;

  const pump = async () => {
    if (pumping || disposed) return;
    pumping = true;
    try {
      while (queue.length > 0) {
        const next = queue.shift();
        if (!next) break;
        const { tag, action } = next;
        setSyncPending(count => count + 1);
        try {
          const state = await api.headlessBrowserControl(props.threadId, tag, action);
          if (disposed) return;
          if (state && tag === tabTag() && !switching()) {
            setView(prev => prev ? { ...prev, ...state } : prev);
            if (typeof state.url === "string" && !addressEditing) setAddress(state.url);
          }
        } catch (reason) {
          showToast(`操作失败：${String(reason)}`);
        } finally {
          setSyncPending(count => Math.max(0, count - 1));
        }
      }
    } finally {
      pumping = false;
    }
  };

  const send = (action: HeadlessBrowserAction) => {
    const tag = tabTag();
    if (!tag || switching()) return;
    if (action.action === "pointer" && action.phase === "move") {
      // 只合并紧邻的队尾 move：既压住高频坐标，又不破坏 down/move/up 顺序。
      const last = queue[queue.length - 1];
      if (last?.tag === tag && last.action.action === "pointer" && last.action.phase === "move") {
        queue[queue.length - 1] = { tag, action };
        return;
      }
      // 队列已满就别再塞 move 了，保里真正有副作用的动作。
      if (queue.length >= MAX_QUEUE) return;
      queue.push({ tag, action });
      void pump();
      return;
    }
    if (queue.length >= MAX_QUEUE) {
      if (action.action !== "click" && action.action !== "type" && action.action !== "press") return;
      queue.shift();
    }
    queue.push({ tag, action });
    void pump();
  };

  // ---------------------------------------------------------------- 缩放 / 平移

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
    if (operating()) {
      // 操作模式：滚轮交给页面。高刷触控板一秒几十个事件，必须 50ms 累加合并，
      // 否则 32 条队列瞬间打爆、滚动也不眼。
      const point = toViewport(event.clientX, event.clientY, true);
      if (!point) return;
      wheelPending.x = point.x;
      wheelPending.y = point.y;
      wheelPending.deltaX += event.deltaX;
      wheelPending.deltaY += event.deltaY;
      if (wheelTimer === 0) {
        wheelTimer = window.setTimeout(flushWheel, 50);
      }
      return;
    }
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

  /** 屏幕坐标 → 页面视口坐标：按当前缩放/平移反算，任何缩放下落点都准。
   *  clamp=false 时落在图像外直接返回 null：画布留白处的点击不能误点到网页边缘。 */
  const toViewport = (clientX: number, clientY: number, clamp = false): Point | null => {
    if (!picture || !stage) return null;
    const rect = picture.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;
    const size = viewport();
    let x = ((clientX - rect.left) / rect.width) * size.width;
    let y = ((clientY - rect.top) / rect.height) * size.height;
    if (clamp) {
      x = Math.min(size.width, Math.max(0, x));
      y = Math.min(size.height, Math.max(0, y));
    } else if (x < 0 || y < 0 || x > size.width || y > size.height) {
      return null;
    }
    return { x, y };
  };

  // 滚轮累加器：50ms 合并一次，保留最新坐标与增量和。
  const wheelPending = { x: 0, y: 0, deltaX: 0, deltaY: 0 };
  let wheelTimer = 0;
  const flushWheel = () => {
    wheelTimer = 0;
    if (wheelPending.deltaX === 0 && wheelPending.deltaY === 0) return;
    const { x, y, deltaX, deltaY } = wheelPending;
    wheelPending.deltaX = 0;
    wheelPending.deltaY = 0;
    send({ action: "scroll", x, y, deltaX, deltaY });
  };

  // ---------------------------------------------------------------- 指针：查看=平移，操作=直送

  let drag: { sx: number; sy: number; ox: number; oy: number } | null = null;
  /** 操作模式下的手势状态：区分单击/双击与拖拽。 */
  let gesture: { startX: number; startY: number; moved: boolean; down: boolean } | null = null;
  let lastMoveAt = 0;

  const flushPointerUp = (point?: Point) => {
    const current = gesture;
    gesture = null;
    if (!current?.down) return;
    // up 用 clamp：拖到图像外松开也要把“松手”发出去，否则页面以为鼠标还按着。
    const last = point ?? toViewport(current.startX, current.startY, true);
    if (last) send({ action: "pointer", phase: "up", x: last.x, y: last.y });
  };

  const onPointerDown = (event: PointerEvent) => {
    if (!operating()) {
      if (event.button !== 0) return;
      (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
      const current = offset();
      drag = { sx: event.clientX, sy: event.clientY, ox: current.x, oy: current.y };
      setDragging(true);
      return;
    }
    if (event.button !== 0) return;
    event.preventDefault();
    stage?.focus();
    (event.currentTarget as HTMLElement).setPointerCapture?.(event.pointerId);
    gesture = { startX: event.clientX, startY: event.clientY, moved: false, down: false };
  };

  const onPointerMove = (event: PointerEvent) => {
    if (!operating()) {
      if (!drag) return;
      setOffset({ x: drag.ox + event.clientX - drag.sx, y: drag.oy + event.clientY - drag.sy });
      return;
    }
    const current = gesture;
    if (!current) return;
    const dx = event.clientX - current.startX;
    const dy = event.clientY - current.startY;
    if (!current.moved && dx * dx + dy * dy >= DRAG_THRESHOLD_PX * DRAG_THRESHOLD_PX) {
      // 越过阈值才算拖拽：先补一次 down，再节流 move。
      current.moved = true;
      const start = toViewport(current.startX, current.startY);
      if (start) {
        current.down = true;
        send({ action: "pointer", phase: "down", x: start.x, y: start.y });
      }
    }
    if (!current.moved) return;
    const now = Date.now();
    if (now - lastMoveAt < POINTER_MOVE_THROTTLE_MS) return;
    lastMoveAt = now;
    const point = toViewport(event.clientX, event.clientY, true);
    if (point) send({ action: "pointer", phase: "move", x: point.x, y: point.y });
  };

  const onPointerUp = (event: PointerEvent) => {
    if (!operating()) {
      if (!drag) return;
      (event.currentTarget as HTMLElement).releasePointerCapture?.(event.pointerId);
      drag = null;
      setDragging(false);
      return;
    }
    const current = gesture;
    if (!current) return;
    (event.currentTarget as HTMLElement).releasePointerCapture?.(event.pointerId);
    if (!current.moved) {
      // 没动过：按单击/双击送 click，落点是按下时的位置。
      gesture = null;
      const point = toViewport(current.startX, current.startY);
      if (point) {
        send({
          action: "click",
          x: point.x,
          y: point.y,
          button: "left",
          clickCount: event.detail >= 2 ? 2 : 1,
        });
      }
      return;
    }
    flushPointerUp(toViewport(event.clientX, event.clientY, true) ?? undefined);
  };

  const onPointerCancel = () => {
    // 取消/失去捕获：必须补发 up，否则页面侧会一直以为鼠标按着。
    if (operating()) flushPointerUp();
    if (drag) {
      drag = null;
      setDragging(false);
    }
  };

  const onContextMenu = (event: MouseEvent) => {
    if (!operating()) return;
    event.preventDefault();
    const point = toViewport(event.clientX, event.clientY);
    if (point) send({ action: "click", x: point.x, y: point.y, button: "right", clickCount: 1 });
  };

  // ---------------------------------------------------------------- 键盘

  const KEY_NAMES: Record<string, string> = {
    Enter: "Enter",
    Tab: "Tab",
    Escape: "Escape",
    Backspace: "Backspace",
    Delete: "Delete",
    ArrowLeft: "ArrowLeft",
    ArrowRight: "ArrowRight",
    ArrowUp: "ArrowUp",
    ArrowDown: "ArrowDown",
    Home: "Home",
    End: "End",
    PageUp: "PageUp",
    PageDown: "PageDown",
    " ": "Space",
  };

  const onKeyDown = (event: KeyboardEvent) => {
    if (!operating() || !stage || document.activeElement !== stage) return;
    // 输入法组合中的按键不能被当成原始按键送走。
    if (event.isComposing || event.keyCode === 229) return;
    if (event.altKey || event.metaKey) return;
    if (event.ctrlKey) {
      const letter = event.key.toLowerCase();
      const map: Record<string, string> = { a: "Ctrl+A", c: "Ctrl+C", v: "Ctrl+V", x: "Ctrl+X", z: "Ctrl+Z", y: "Ctrl+Y" };
      const name = map[letter];
      if (!name) return;
      event.preventDefault();
      // Escape 等按键要拦住，别让外层 WorkspacePanel 当成关闭侧栏。
      event.stopPropagation();
      send({ action: "press", key: name });
      return;
    }
    const named = event.shiftKey && event.key === "Tab" ? "Shift+Tab" : (KEY_NAMES[event.key] ?? null);
    if (named) {
      event.preventDefault();
      event.stopPropagation();
      send({ action: "press", key: named });
      return;
    }
    if (event.key.length === 1) {
      event.preventDefault();
      event.stopPropagation();
      // 单字符可直接输入；中文/粘贴走下方文本框。
      send({ action: "type", text: event.key });
    }
  };

  // ---------------------------------------------------------------- 操作模式切换

  function leaveOperating() {
    setOperating(false);
    flushWheel();
    flushPointerUp();
    if (drag) {
      drag = null;
      setDragging(false);
    }
  }

  const toggleOperating = () => {
    if (operating()) {
      leaveOperating();
      return;
    }
    if (!tabTag()) return;
    setOperating(true);
    // 立刻聚焦舞台：否则第一次按键会落到别处。
    queueMicrotask(() => stage?.focus());
  };

  // ---------------------------------------------------------------- 标签/导航动作

  const select = (tag: string) => {
    if (tag === (picked() ?? tabTag())) return;
    leaveOperating();
    selectionRevision++;
    setPicked(tag);
    fitted = "";
    queueMicrotask(refresh);
  };

  const newTab = async (url?: string) => {
    if (creatingTab()) return;
    const revision = selectionRevision;
    setCreatingTab(true);
    try {
      const created = await api.headlessBrowserNewTab(props.threadId, url);
      if (disposed || revision !== selectionRevision) return;
      selectionRevision++;
      setSwitchedRealTag(null);
      // 直接切到刚建的标签：否则 poll 会跟回上一个活跃标签。
      if (created?.tag) {
        leaveOperating();
        setPicked(created.tag);
        setAddress(created.url ?? "");
        fitted = "";
      } else {
        setPicked(null);
      }
      queueMicrotask(refresh);
    } catch (reason) {
      showToast(`新建标签页失败：${String(reason)}`);
    } finally {
      setCreatingTab(false);
    }
  };

  const closeTab = async (tag: string) => {
    try {
      await api.headlessBrowserCloseTab(props.threadId, tag);
      if (disposed) return;
      selectionRevision++;
      if (tag === tabTag()) leaveOperating();
      if (picked() === tag) setPicked(null);
      queueMicrotask(refresh);
    } catch (reason) {
      showToast(`关闭标签页失败：${String(reason)}`);
    }
  };

  const openInChrome = async () => {
    const tag = tabTag();
    if (!tag || opening()) return;
    setOpening(true);
    try {
      const result = await api.headlessBrowserOpen(tag, props.threadId, true);
      const detail = result.warnings.length
        ? result.warnings[0]
        : `同步 ${result.cookies} 个 cookie、${result.localStorage} 条 localStorage`;
      if (result.switched && result.tabTag) {
        setSwitchedRealTag(result.tabTag);
        leaveOperating();
        showToast(`已在有头 Chrome 打开并切换控制（${result.tabTag}）：${detail}`);
      } else if (result.tabTag) {
        showToast(`已在 Chrome 打开：${detail}`);
      } else {
        showToast(`真实浏览器没有接管新标签：${detail}`);
      }
    } catch (reason) {
      showToast(`打开到真实浏览器失败：${reason}`);
    } finally {
      setOpening(false);
    }
  };

  const goTo = () => {
    const url = address().trim();
    if (!url || !tabTag()) return;
    send({ action: "goto", url });
  };

  const sendText = () => {
    const text = typedText();
    // 不用 trim()：用户可能就是要发一个空格。
    if (!text) return;
    send({ action: "type", text });
    setTypedText("");
  };

  const zoomLabel = createMemo(() => `${Math.round(zoom() * 100)}%`);

  // ---------------------------------------------------------------- 生命周期

  let unlistenFrame: (() => void) | null = null;
  let unlistenManual: (() => void) | null = null;
  let unlistenSwitched: (() => void) | null = null;
  const onVisibilityChange = () => {
    if (document.hidden) {
      // 页面藏起来时松开的手势永远收不到 up：主动补齐，避免页面侧卡住。
      flushPointerUp();
      return;
    }
    if (!disposed) refresh();
  };
  onSettled(() => {
    void poll();
    document.addEventListener("visibilitychange", onVisibilityChange);
    void listen<{ threadId?: string | null; tabTag: string; image: string }>("headless:frame", (e) => {
      if (disposed) return;
      const p = e.payload;
      if (!p?.tabTag || !p?.image) return;
      if (p.threadId !== props.threadId) return;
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
    // 手动导航（回退/前往/跳转）后标签地址变了：更新顶部标签与地址栏。
    void listen<{ threadId?: string | null }>("headless:manual", (e) => {
      if (disposed) return;
      if (e.payload?.threadId !== props.threadId) return;
      refresh();
    }).then((fn) => {
      if (disposed) fn();
      else unlistenManual = fn;
    });
    void listen<{ threadId?: string | null; realTabTag?: string | null; toTab?: string | null }>("headless:switched-headed", (e) => {
      if (disposed) return;
      if (e.payload?.threadId !== props.threadId) return;
      const realTag = e.payload?.realTabTag ?? e.payload?.toTab;
      if (realTag) setSwitchedRealTag(realTag);
    }).then((fn) => {
      if (disposed) fn();
      else unlistenSwitched = fn;
    });
  });
  onCleanup(() => {
    disposed = true;
    window.clearTimeout(timer);
    document.removeEventListener("visibilitychange", onVisibilityChange);
    unlistenFrame?.();
    unlistenManual?.();
    unlistenSwitched?.();
    // 卸载时若还按着鼠标或还有待发滚轮，都补出去，别让目标页永远处于拖拽中。
    flushWheel();
    window.clearTimeout(wheelTimer);
    flushPointerUp();
  });

  return (
    <div class="browser-view">
      <div class="workspace-toolbar browser-tabbar">
        <div ref={tabStrip} class="browser-tab-list" role="tablist" aria-label="无头浏览器标签">
          <For each={tabs()}>
            {(tab) => (
              <span class={{ "browser-tab-wrap": true, active: tab.tag === tabTag() }}>
                <button
                  role="tab"
                  aria-selected={tab.tag === tabTag() ? "true" : "false"}
                  class={{ "browser-tab": true, active: tab.tag === tabTag() }}
                  title={tab.url || tab.tag}
                  onClick={() => select(tab.tag)}
                >
                  {tab.title || tab.url || tab.tag}
                </button>
                <button
                  class="browser-tab-close"
                  aria-label={`关闭标签页 ${tab.title || tab.url || tab.tag}`}
                  title="关闭该标签页"
                  onClick={(event) => {
                    event.stopPropagation();
                    void closeTab(tab.tag);
                  }}
                >
                  ×
                </button>
              </span>
            )}
          </For>
        </div>
        <button
          aria-label="新建标签页"
          title="新建标签页（会启动无头浏览器）"
          disabled={creatingTab()}
          onClick={() => void newTab()}
        >
          +
        </button>
        <button
          class={{ "browser-operate-btn": true, active: operating() }}
          aria-label={operating() ? "退出操作" : "开始操作"}
          title={tabTag() ? (operating() ? "退出操作模式（恢复缩放/平移）" : "开始操作：直接点击、拖动、滚动和输入网页") : "先打开或选中一个标签页"}
          disabled={!tabTag() || switching()}
          onClick={toggleOperating}
        >
          <span class={`browser-op-badge ${syncPending() > 0 ? "busy" : operating() ? "on" : "idle"}`}>
            {syncPending() > 0 ? "同步中…" : operating() ? "操作中" : "查看中"}
          </span>
          {operating() ? "退出操作" : "开始操作"}
        </button>
        <Show when={!operating()}>
          <button
            aria-label="重置缩放"
            title="重置缩放为自适应宽度"
            onClick={() => {
              fitted = "";
              setZoom(1);
              setOffset({ x: 0, y: 0 });
              fit();
            }}
          >
            {zoomLabel()}
          </button>
        </Show>
        <button
          class={{ "browser-operate-btn": true, active: !!switchedRealTag() }}
          aria-label="在真实浏览器打开并切换控制"
          title={switchedRealTag()
            ? `已切换本会话控制到真实 Chrome（${switchedRealTag()}）；再次点击可重新同步打开`
            : "在真实 Chrome 打开当前页面、回写登录态，并将本会话 AI 控制切换到该有头标签"}
          disabled={!tabTag() || switching() || opening()}
          onClick={() => void openInChrome()}
        >
          <IconBrowser size={14} />
          {opening() ? "切换中…" : switchedRealTag() ? "已切有头" : "切到有头"}
        </button>
        <button aria-label="刷新画面" title="立即刷新画面（并续命实时推流）" onClick={refresh}>
          <IconRefresh size={14} />
        </button>
      </div>
      <div
        ref={stage}
        class={["browser-stage", { "is-dragging": dragging(), "is-operating": operating() }]}
        tabindex={operating() ? 0 : -1}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerCancel}
        onLostPointerCapture={onPointerCancel}
        onContextMenu={onContextMenu}
        onKeyDown={onKeyDown}
      >
        <Show
          when={activeImage()}
          fallback={
            <div class="browser-hint browser-hint-stack">
              <span>
                {view() === null
                  ? "正在连接无头浏览器…"
                  : !running()
                    ? "无头浏览器未启动：AI 第一次调用浏览器工具时自动打开，也可以直接新建标签页"
                    : error() || view()?.imageError || (tabs().length === 0 ? "本会话还没有打开过页面：新建一个标签页，或让 AI 用 browser_tabs 打开" : "等待画面…")}
              </span>
              <Show when={view() !== null}>
                <button class="btn secondary small" disabled={creatingTab()} onClick={() => void newTab()}>
                  + 新建标签页
                </button>
              </Show>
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
      <Show
        when={operating()}
        fallback={
          <div class="browser-status" title={view()?.notice ?? ""}>
            {switchedRealTag()
              ? `已将本会话 AI 浏览器控制切换至有头 Chrome（${switchedRealTag()}） · 后续操作将直接作用于真实 Chrome`
              : (view()?.notice
                ?? (!running()
                  ? "智能双引擎模式已开启：无头浏览器按需启动，已打开的真实 Chrome 标签可直接接管"
                  : `点「开始操作」直接操控无头画面，或点「切到有头」打开真实 Chrome 并切换控制 · ${view()?.url ?? ""}${view()?.loading ? " · 加载中" : ""}`))}
          </div>
        }
      >
        <div class="browser-controls">
          <div class="browser-controls-row">
            <button title="向上滚动一屏" onClick={() => send({ action: "scroll", x: viewport().width / 2, y: viewport().height / 2, deltaY: -600 })}>
              上滚
            </button>
            <button title="向下滚动一屏" onClick={() => send({ action: "scroll", x: viewport().width / 2, y: viewport().height / 2, deltaY: 600 })}>
              下滚
            </button>
            <input
              class="browser-text-input"
              aria-label="输入文字发送到网页"
              placeholder={view()?.editable ? "输入文字或粘贴，回车发送到焦点输入框" : "先点击页面里的输入框，再在这里输入"}
              value={typedText()}
              onInput={(e) => setTypedText(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key !== "Enter") return;
                e.preventDefault();
                // 中文输入法确认候选词时的 Enter 不能当成提交。
                if (e.isComposing || e.keyCode === 229) return;
                sendText();
              }}
            />
            <button disabled={!typedText()} onClick={sendText}>
              发送文字
            </button>
            <button title="在页面里按回车" onClick={() => send({ action: "press", key: "Enter" })}>
              回车
            </button>
          </div>
          <details class="browser-controls-more">
            <summary>更多按键与网址</summary>
            <div class="browser-controls-row">
              <For
                each={[
                  ["Tab", "Tab"],
                  ["Shift+Tab", "Shift+Tab"],
                  ["Esc", "Escape"],
                  ["退格", "Backspace"],
                  ["全选", "Ctrl+A"],
                  ["←", "ArrowLeft"],
                  ["→", "ArrowRight"],
                  ["↑", "ArrowUp"],
                  ["↓", "ArrowDown"],
                ] as const}
              >
                {([label, key]) => (
                  <button title={key} onClick={() => send({ action: "press", key })}>
                    {label}
                  </button>
                )}
              </For>
            </div>
            <div class="browser-controls-row">
              <button onClick={() => send({ action: "back" })}>后退</button>
              <button onClick={() => send({ action: "forward" })}>前进</button>
              <button onClick={() => send({ action: "reload" })}>重载</button>
            </div>
            <div class="browser-controls-row">
              <input
                class="browser-text-input"
                aria-label="网址"
                placeholder="输入网址后前往（如 example.com）"
                value={address()}
                onFocus={() => { addressEditing = true; }}
                onBlur={() => { addressEditing = false; }}
                onInput={(e) => setAddress(e.currentTarget.value)}
                onKeyDown={(e) => {
                  if (e.key !== "Enter") return;
                  e.preventDefault();
                  goTo();
                }}
              />
              <button onClick={goTo}>前往</button>
            </div>
          </details>
        </div>
      </Show>
    </div>
  );
}
