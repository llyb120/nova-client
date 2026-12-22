import { createEffect, onSettled } from "solid-js";
import { setTheme, state } from "../../store";
import { IconMoon, IconSun } from "../icons";
import { HomeThemePicker } from "../ThemePicker";
import "./jeanne.css";

export function JeanneMenu() {
  let menu!: HTMLDetailsElement;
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
    <details ref={menu} class="jeanne-menu">
      <summary aria-label="切换 Fate 角色">
        <svg width="16" height="18" viewBox="0 0 20 24" fill="currentColor" aria-hidden="true">
          <path d="M10 0C3 8 10 10 9 16H8C7 6-3 7 1 15C3 11 6 14 6 16H4V18H8L6 21L9 20L10 24L11 20L14 21L12 18H16V16H14C14 14 17 11 19 15C23 7 13 6 12 16H11C10 10 17 8 10 0Z"/>
        </svg>
        {state.theme === "fate-jeanne" ? "Ruler" : "Avenger"}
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

// Each WebP is a 4 × 5 contact sheet. Hold the poses on the original 24 fps
// timeline, with separate camera motion so the hit and recoil stay sharp.
const ruler = {
  url: new URL("../../assets/fate/jeanne/ruler.webp", import.meta.url).href,
  cuts: [0, 6, 10, 17, 23, 30, 38, 42, 47, 49, 50, 55, 60, 64, 67, 70, 73, 79, 85, 93],
};
const avenger = {
  url: new URL("../../assets/fate/jeanne/avenger.webp", import.meta.url).href,
  cuts: [0, 8, 12, 16, 23, 32, 38, 41, 47, 49, 50, 55, 60, 63, 66, 69, 71, 79, 85, 93],
};
const frames = 104;
const duration = frames * 1000 / 24;

export function JeanneBattle(props: { enabled: boolean; art: string }) {
  let stage!: HTMLButtonElement, lens!: HTMLSpanElement, sheet!: HTMLImageElement;
  let previous: string | undefined;
  let skip: (() => void) | undefined;
  createEffect(
    () => [props.art, props.enabled, state.theme] as const,
    ([art, enabled, theme]) => {
      const from = previous;
      previous = art;
      if (!enabled || !from || from === art || document.hidden) return;
      const clip = theme === "fate-jeanne" ? ruler : avenger;
      const owner = new AbortController();
      const { signal } = owner;
      let timeout: number;
      const stop = () => {
        if (signal.aborted) return;
        owner.abort();
        clearTimeout(timeout);
        skip = undefined;
        stage.hidden = true;
        stage.style.backgroundImage = "";
        for (const animation of stage.getAnimations({ subtree: true })) animation.cancel();
        sheet.removeAttribute("src");
      };
      skip = stop;
      document.addEventListener("visibilitychange", stop, { signal });
      window.addEventListener("keydown", e => { if (e.key === "Escape") stop(); }, { signal });
      // Commit the user's choice immediately. Mask the new poster until the
      // first cel is ready, and never block the workspace on a slow relay.
      stage.style.backgroundImage = "url(" + from + ")";
      stage.hidden = false;
      lens.hidden = true;
      timeout = window.setTimeout(stop, 1500);
      sheet.src = clip.url;
      sheet.decode().then(() => {
        if (signal.aborted) return;
        clearTimeout(timeout);
        stage.style.backgroundImage = "";
        lens.hidden = false;
        sheet.animate(clip.cuts.map((frame, i) => ({
          offset: frame / frames,
          transform: `translate(${-(i % 4) * 25}%, ${-Math.floor(i / 4) * 20}%)`,
          easing: "steps(1, end)",
        })), { duration, fill: "forwards" });
        lens.animate([
          [0, 1.01], [15, 1.055], [23, 1.01], [46, 1.065], [49, 1.01],
          [50, 1.095], [55, 1.015], [72, 1.065], [79, 1.01], [85, 1.085], [93, 1.04], [104, 1.01],
        ].map(([frame, zoom]) => ({ offset: frame / frames, transform: "scale(" + zoom + ")" })), duration);
        const dissolve = stage.animate([{ opacity: 1, offset: .94 }, { opacity: 0 }], duration);
        dissolve.onfinish = stop;
      }).catch(stop);
      return stop;
    },
  );
  return (
    <button type="button" ref={stage} hidden class="jeanne-battle" aria-label="跳过宝具动画" onClick={() => skip?.()}>
      <span class="jeanne-screen"><span ref={lens} hidden><img ref={sheet} alt="" draggable={false} /></span></span>
    </button>
  );
}
