import { createEffect, createSignal, untrack } from "solid-js";
import { listen } from "@tauri-apps/api/event";
import { api } from "./ipc";
import { isTauriRuntime } from "./starlink/env";
import { isStarlinkActive } from "./starlink/bridge";

export const localDesktop = () => isTauriRuntime() && !isStarlinkActive();
export type VegaRoute = { server: string; endpoint: string; scope: string; target: string; targetType: string; legacy: boolean };
export type VegaTarget = { key: string; route: VegaRoute; name: string; type: string; canVerify: boolean; repo?: string; reasonCode?: string; executorName?: string };
export type VegaTask = { key: string; route: VegaRoute; taskId: string; title: string; status: string; targetName: string; source: string; canTake: boolean; canPreview?: boolean; reasonCode?: string; repo?: string; branch?: string; sha?: string; ref?: string; summary?: string };
type Catalog = { available: boolean; status: "empty" | "loading" | "stale" | "ready" | "partial"; targets: VegaTarget[]; tasks: VegaTask[] };
const initial: Catalog = {available:false, status:"loading", targets:[], tasks:[]};
const [catalog, setCatalog] = createSignal(initial);
export const vegaCatalog = catalog;
export const vegaAvailable = () => catalog().available;
let request: (reset?: boolean) => void = () => {};
export const refreshVega = () => request();

export function trackVegaAvailability() {
  createEffect(localDesktop, (desktop) => {
    if (!desktop) return;
    let closed = false, generation = 0, pending = false;
    let timer: number | undefined;
    let unlisten: (() => void) | undefined;
    const poll = () => { if (!closed && untrack(vegaAvailable) && untrack(localDesktop)) void api.vega("poll").catch(() => {}); };
    const refresh = async (reset = false) => {
      if (closed || !untrack(localDesktop)) return;
      if (reset) { generation++; pending = false; setCatalog(initial); }
      if (pending) return;
      pending = true;
      const current = generation;
      const live = () => !closed && current === generation && untrack(localDesktop);
      try {
        const cached = await api.vega<Catalog>("catalog");
        if (!live()) return;
        setCatalog(cached);
        const fresh = await api.vega<Catalog>("catalog_refresh");
        if (live()) setCatalog(fresh);
        if (live() && fresh.available && timer === undefined) {
          poll();
          timer = window.setInterval(poll,25_000);
        } else if (live() && !fresh.available && timer !== undefined) {
          window.clearInterval(timer);
          timer = undefined;
        }
      } catch {
        if (live()) setCatalog(prev => ({...initial,available:prev.available,status:"partial"}));
      } finally {
        if (live()) pending = false;
      }
    };
    request = (reset) => void refresh(reset);
    const onFocus = () => request();
    void listen("lyra:config-changed", () => request(true)).then(stop => {
      if (closed) { stop(); return; }
      unlisten = stop;
      request();
    }).catch(() => request());
    window.addEventListener("focus", onFocus);
    return () => {
      closed = true;
      request = () => {};
      setCatalog(initial);
      unlisten?.();
      window.removeEventListener("focus", onFocus);
      window.clearInterval(timer);
    };
  });
}
