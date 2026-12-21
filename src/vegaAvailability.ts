import { createEffect, createSignal, untrack } from "solid-js";
import { listen } from "@tauri-apps/api/event";
import { api } from "./ipc";
import { isTauriRuntime } from "./starlink/env";
import { isStarlinkActive } from "./starlink/bridge";

export const localDesktop = () => isTauriRuntime() && !isStarlinkActive();
const [available, setAvailable] = createSignal(false);
export const vegaAvailable = available;

// Mounted once by the app, not by each session or split pane. The local backend
// verifies enabled HTTP MCP connections with read-only tool calls before exposing Vega handoff.
export function trackVegaAvailability() {
  createEffect(localDesktop, (desktop) => {
    if (!desktop) return;
    let closed = false, configured = false, generation = 0;
    let timer: number | undefined;
    let unlisten: (() => void) | undefined;
    const poll = () => { if (!closed && configured && untrack(localDesktop)) void api.vega("poll").catch(() => {}); };
    const refresh = async () => {
      const current = ++generation;
      const ready = await api.vega<boolean>("available").catch(() => false);
      if (closed || generation !== current || !untrack(localDesktop)) return;
      configured = ready === true;
      setAvailable(configured);
      if (ready === true && timer === undefined) {
        poll();
        timer = window.setInterval(poll, 25_000);
      } else if (ready !== true && timer !== undefined) {
        window.clearInterval(timer);
        timer = undefined;
      }
    };
    // Subscribe first, then read: saves racing startup cannot be missed.
    void listen("lyra:config-changed", refresh).then(stop => {
      if (closed) { stop(); return; }
      unlisten = stop;
      void refresh();
    }).catch(() => { if (!closed) void refresh(); });
    window.addEventListener("focus", refresh);
    return () => {
      closed = true;
      setAvailable(false);
      unlisten?.();
      window.removeEventListener("focus", refresh);
      window.clearInterval(timer);
    };
  });
}
