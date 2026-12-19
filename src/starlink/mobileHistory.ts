import { createEffect, createSignal, onSettled } from "solid-js";
import { isMobileViewport } from "../responsive";
import type { state } from "../store";

type Dismiss = () => void;
type Layer = { dismiss: Dismiss; reopen?: () => void };
type Route = { target: string; view: typeof state.view; id: string | null; mirrored: boolean };
type Marker = { index: number; layer: boolean };

type Depth = "popup" | "content";
const [layers, setLayers] = createSignal<{ dismiss: Dismiss; depth: Depth }[]>([]);
export const mobileDismiss = (depth: Depth) => layers().findLast(item => item.depth === depth)?.dismiss;
const [canGoBack, setCanGoBack] = createSignal(false);
export { canGoBack };

export function useMobileDismiss(open: () => boolean, dismiss: Dismiss, depth: Depth = "popup") {
  createEffect(() => isMobileViewport() && open(), active => {
    if (!active) return;
    setLayers(list => [...list, { dismiss, depth }]);
    return () => setLayers(list => list.filter(item => item.dismiss !== dismiss));
  });
}

function marker(): Marker | undefined {
  const entry = history.state?.novaMobile;
  return Number.isSafeInteger(entry?.index) && entry.index >= 0 && typeof entry.layer === "boolean" ? entry : undefined;
}

function same(a: Route, b: Route) {
  return a.target === b.target && a.view === b.view && a.id === b.id;
}

// 直达、扫码和被动重连时，Chromium 可跳过首次触摸前的 pushState，且不派发 popstate。
// 支持 CloseWatcher 的浏览器可将 Android 系统返回作为关闭请求。仅在未交互的详情页
// 使用它；首次真实交互后交回浏览器，不在首页拦截退出，也不取消任何跨文档导航。
function watchPassiveClose(back: () => void) {
  type Watcher = new (options: { signal: AbortSignal }) => EventTarget;
  const CloseWatcher = (window as Window & { CloseWatcher?: Watcher }).CloseWatcher;
  if (!CloseWatcher || navigator.userActivation?.hasBeenActive !== false) return;
  const lifetime = new AbortController();
  const signal = lifetime.signal;
  const watcher = new CloseWatcher({ signal });
  const release = () => {
    if (navigator.userActivation.hasBeenActive) lifetime.abort();
  };
  window.addEventListener("pointerup", release, { capture: true, signal });
  window.addEventListener("keydown", release, { capture: true, signal });
  watcher.addEventListener("close", () => {
    lifetime.abort();
    back();
  }, { signal });
  return () => lifetime.abort();
}

// 浏览器仅保存层级。目标、会话和恢复动作只存在当前文档内，刷新、切换目标后均不可重放。
export function mountMobileBack(
  read: () => Route,
  top: () => Layer | undefined,
  valid: (route: Route) => boolean,
  restore: (route: Route) => void,
) {
  let routes: Route[] = [];
  let index = 0;
  let layer: Layer | undefined;
  let reopen: Dismiss | undefined;
  let resuming = false;
  let removing = false;
  let pending = false;
  const write = (push: boolean, overlay = false) => {
    const state = { ...history.state, novaMobile: { index, layer: overlay } };
    if (push) history.pushState(state, "");
    else history.replaceState(state, "");
  };
  const sync = () => {
    pending = false;
    if (removing) return;
    if (!isMobileViewport()) {
      setCanGoBack(false);
      // 横屏或变宽时不拦截桌面导航。没有浮层的普通会话栈可在转回手机时继续使用。
      if (layer) routes = [];
      layer = undefined;
      reopen = undefined;
      return;
    }
    const route = read();
    const next = top();
    if (!routes.length || routes[0].target !== route.target || marker()?.index !== index) {
      const old = marker();
      index = (old?.index ?? 0) + (old?.layer ? 1 : 0);
      resuming = index > 0;
      routes = [{ target: route.target, view: "home", id: null, mirrored: false }];
      routes[index] = routes[0];
      layer = undefined;
      reopen = undefined;
      write(false);
    }
    const current = routes[index];
    if (!same(current, route)) {
      // 用选择器的位置承接所选会话。Host 移除当前标签时就地替换，不留下已关闭的终端入口。
      const replace = (resuming && !layer) || (current.mirrored && !valid(current));
      if (!replace) index++;
      routes.length = index + 1;
      routes[index] = route;
      // If a Host close changes the selection underneath an open manager,
      // its existing history entry still points at this same route index.
      // Replacing it and pushing the manager again would swallow one Back.
      if (!replace || !layer || !marker()?.layer) {
        write(!replace && !layer);
        layer = undefined;
        reopen = undefined;
      }
      resuming = false;
    }
    setCanGoBack(index > 0);
    if (next) {
      if (!layer && !marker()?.layer) write(true, true);
      layer = next;
      reopen = next.reopen;
    } else if (layer && marker()?.layer) {
      layer = undefined;
      removing = true;
      history.back();
    }
  };
  // 合并同一事件里的关弹窗、选中标签和更新分屏，避免产生中间历史。
  const schedule = () => {
    if (!pending) queueMicrotask(sync);
    pending = true;
  };
  const pop = () => {
    const entry = marker();
    const closing = removing;
    removing = false;
    if (!isMobileViewport() || !entry || !routes.length || routes[0].target !== read().target) return;
    if (closing) { schedule(); return; }
    if (layer) {
      const dismiss = layer.dismiss;
      layer = undefined;
      dismiss();
      // 若只关掉了工作区里的确认框，下一次返回仍交给工作区。
      schedule();
      return;
    }
    if (entry.layer) {
      // Forward 可恢复普通列表，但决不复活确认操作或文件选择请求。
      if (reopen) reopen();
      else history.back();
      return;
    }
    // 跳过已关闭的目标标签、切换目标/刷新前的记录和自动切到同一标签形成的重复位置。
    const direction = Math.sign(entry.index - index);
    const current = read();
    let dest = entry.index;
    while (direction && dest > 0 && dest < routes.length &&
      (!routes[dest] || !valid(routes[dest]) || same(current, routes[dest]))) {
      dest += direction;
    }
    if (dest >= routes.length) dest = index;
    if (dest !== entry.index) {
      history.go(dest - entry.index);
      return;
    }
    const target = routes[dest];
    index = entry.index;
    resuming = false;
    if (!same(current, target)) restore(target);
    schedule();
  };
  createEffect(() => isMobileViewport() ? [read(), top()] : null, schedule);
  createEffect(() => {
    if (!isMobileViewport() || !canGoBack()) return;
    const route = read();
    if (route.view === "home" && !route.id) return;
    return !!top();
  }, overlay => {
    if (overlay === undefined) return;
    return watchPassiveClose(() => {
      const entry = marker();
      if (!removing && index > 0 && entry?.index === index && entry.layer === overlay &&
        routes[0]?.target === read().target) history.back();
    });
  });
  onSettled(() => {
    window.addEventListener("popstate", pop);
    return () => window.removeEventListener("popstate", pop);
  });
}
