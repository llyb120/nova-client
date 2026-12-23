import { createEffect, createSignal, onSettled } from "solid-js";
import { useMobileDismiss } from "../../starlink/mobileHistory";
import { setTheme, state } from "../../store";
import { themeModule } from "../../themeAssets";
import { IconMoon, IconSun } from "../icons";
import { HomeThemePicker } from "../ThemePicker";
import { playManga } from "./jeanneManga";
import { animate } from "./motion";
import "./jeanne.css";

export function JeanneMenu(props: { label: string; onOpen: () => void }) {
  let menu!: HTMLDetailsElement;
  const [open, setOpen] = createSignal(false);
  useMobileDismiss(open, () => { menu.open = false; });
  onSettled(() => {
    const close = (e: Event) => {
      if (!menu.contains(e.target as Node)) menu.open = false;
    };
    const escape = (e: KeyboardEvent) => {
      if (e.key === "Escape" && menu.open) {
        menu.open = false;
        menu.querySelector("summary")?.focus();
      }
    };
    document.addEventListener("pointerdown", close);
    document.addEventListener("focusin", close);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", close);
      document.removeEventListener("focusin", close);
      document.removeEventListener("keydown", escape);
    };
  });
  return (
    <details ref={menu} class="jeanne-menu" onToggle={() => {
      setOpen(menu.open);
      if (menu.open) props.onOpen();
    }}>
      <summary aria-label="切换 Fate 角色">
        <svg width="16" height="18" viewBox="0 0 20 24" fill="currentColor" aria-hidden="true">
          <path d="M10 0C3 8 10 10 9 16H8C7 6-3 7 1 15C3 11 6 14 6 16H4V18H8L6 21L9 20L10 24L11 20L14 21L12 18H16V16H14C14 14 17 11 19 15C23 7 13 6 12 16H11C10 10 17 8 10 0Z"/>
        </svg>
        {props.label}
        <svg width="10" height="6" viewBox="0 0 10 6" aria-hidden="true"><path d="M1 1l4 4 4-4" stroke="currentColor" fill="none" /></svg>
      </summary>
      <div onClick={() => { menu.open = false; }}><HomeThemePicker /></div>
    </details>
  );
}

export function JeanneSwitch() {
  return (
    <div class="jeanne-switch" role="group" aria-label="宝具对决">
      <button type="button" title="贞德 · 吾主在此" aria-label="贞德 · 亮色"
        aria-pressed={state.theme === "fate-jeanne" ? "true" : "false"}
        onClick={() => { if (state.theme !== "fate-jeanne") setTheme("fate-jeanne"); }}>
        <IconSun size={18} />
      </button>
      <button type="button" title="黑贞德 · 咆哮吧，吾之愤怒" aria-label="黑贞德 · 暗色"
        aria-pressed={state.theme === "fate-jeanne-alter" ? "true" : "false"}
        onClick={() => { if (state.theme !== "fate-jeanne-alter") setTheme("fate-jeanne-alter"); }}>
        <IconMoon size={18} />
      </button>
    </div>
  );
}

const ruler = new URL("../../assets/fate/jeanne/ruler.webp", import.meta.url).href;
const avenger = new URL("../../assets/fate/jeanne/avenger.webp", import.meta.url).href;

const loadWind = themeModule("jeanneWind", () => import("./jeanneWind"));

export function JeanneWind(props: {
  enabled: boolean; dark: boolean; closeup?: boolean; art: HTMLImageElement; revision?: number;
}) {
  let canvas!: HTMLCanvasElement;
  createEffect(
    () => [props.enabled, props.dark, props.revision] as const,
    ([enabled, dark]) => {
      if (!enabled) return;
      const img = props.art;
      const animation = animate(canvas, false, "on", async (ctx, signal) => {
        canvas.addEventListener("contextlost", () => canvas.classList.remove("ready"), { signal });
        const [module] = await Promise.all([loadWind(), img.decode()]);
        if (signal.aborted) return { paint() {} };
        return module.jeanneWind(ctx, img, dark, !!props.closeup);
      });
      return () => {
        animation.dispose();
        canvas.classList.remove("ready");
      };
    },
  );
  return <canvas ref={canvas} class="jeanne-wind" aria-hidden="true" />;
}

export function JeanneBattle(props: {
  enabled: boolean; art: string; title: string; playing: boolean; onPlaying: (active: boolean) => void;
}) {
  let stage!: HTMLButtonElement, page!: HTMLCanvasElement, sheet!: HTMLImageElement;
  let previous: string | undefined;
  let skip: (() => void) | undefined;
  useMobileDismiss(() => props.playing, () => skip?.());
  createEffect(
    () => [props.art, props.enabled, state.theme] as const,
    ([art, enabled, theme]) => {
      const from = previous;
      previous = art;
      if (!enabled || !from || from === art || document.hidden) return;
      const owner = new AbortController();
      const { signal } = owner;
      let timeout: number, dispose: (() => void) | undefined;
      const stop = () => {
        if (signal.aborted) return;
        owner.abort();
        clearTimeout(timeout);
        skip = undefined;
        props.onPlaying(false);
        stage.hidden = true;
        stage.style.backgroundImage = "";
        dispose?.();
        sheet.removeAttribute("src");
      };
      skip = stop;
      document.addEventListener("visibilitychange", stop, { signal });
      window.addEventListener("keydown", e => { if (e.key === "Escape") stop(); }, { signal });
      // Never hold up the new workspace for a slow or unavailable relay.
      stage.style.backgroundImage = "url(" + from + ")";
      stage.hidden = false;
      props.onPlaying(true);
      page.hidden = true;
      timeout = window.setTimeout(stop, 1500);
      sheet.src = theme === "fate-jeanne" ? ruler : avenger;
      sheet.decode().then(() => {
        if (signal.aborted) return;
        clearTimeout(timeout);
        page.hidden = false;
        dispose = playManga(stage, page, sheet, theme === "fate-jeanne-alter", props.title, stop);
      }).catch(stop);
      return stop;
    },
  );
  return (
    <button type="button" ref={stage} hidden class="jeanne-battle" aria-label="跳过宝具动画" onClick={() => skip?.()}>
      <img ref={sheet} alt="" hidden />
      <canvas ref={page} hidden class="jeanne-page" aria-hidden="true" />
    </button>
  );
}
