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

// Both pages share one 2 × 4 atlas per outcome. The browser moves the
// panels on one clock, with no per-frame JS.
const ruler = new URL("../../assets/fate/jeanne/ruler.webp", import.meta.url).href;
const avenger = new URL("../../assets/fate/jeanne/avenger.webp", import.meta.url).href;

function playSpread(stage: HTMLElement, finish: () => void) {
  const move = (selector: string, start: number, duration: number, frames: Keyframe[], easing = "ease-out") =>
    stage.querySelector(selector)!.animate(frames, { delay: start, duration, easing, fill: "both" });
  const enter = (selector: string, start: number, duration: number, x: number, y: number) =>
    move(selector, start, duration, [
      { transform: `translate(${x}%, ${y}%)`, opacity: 0 },
      { opacity: 1, offset: .52 },
      { transform: "translate(0, 0)", opacity: 1 },
    ], "cubic-bezier(.2,.68,.24,1)");
  const push = (selector: string, start: number, duration: number, from: number, to: number) =>
    move(selector, start, duration, [{ scale: from }, { scale: to }]);
  const appear = [{ opacity: 0 }, { opacity: 1 }];

  // Portrait, gaze and the raised standard accumulate on the first page.
  move(".jeanne-paper", 0, 540, appear);
  enter(".jeanne-oath", 0, 390, -45, 0);
  enter(".jeanne-gaze", 160, 350, 58, 0);
  move(".jeanne-iris", 490, 135, appear);
  push(".jeanne-gaze .jeanne-ink", 170, 1530, 1.01, 1.17);
  enter(".jeanne-raise", 440, 360, 12, 65);
  enter(".jeanne-invocation", 600, 320, 0, 14);

  // Impact opens the second spread. Its bottom panel breaks out to full
  // bleed, leaving the losing character in a final sliver of the page.
  enter(".jeanne-strike", 1490, 305, -12, -70);
  enter(".jeanne-guard", 1640, 315, 55, 0);
  move(".jeanne-verse", 1650, 360, [{ opacity: 1 }, { opacity: 0 }]);
  enter(".jeanne-clash", 1800, 320, 0, 38);
  push(".jeanne-strike .jeanne-ink", 1490, 1100, 1.19, 1.01);
  move(".jeanne-clash", 2450, 500, [
    { clipPath: "polygon(0 61%,100% 43%,100% 100%,0 100%)" },
    { clipPath: "polygon(0 0,100% 0,100% 100%,0 100%)" },
  ], "cubic-bezier(.65,0,.16,1)");
  move(".jeanne-clash .jeanne-ink", 2450, 500, [
    { transform: "translateY(27%) scale(1.1)" }, { transform: "translateY(0) scale(1)" },
  ], "cubic-bezier(.65,0,.16,1)");
  push(".jeanne-clash", 2950, 1260, 1, 1.09);
  enter(".jeanne-recoil", 3000, 290, 70, 0);
  move(".jeanne-recoil", 3740, 370, [{ translate: "0 0" }, { translate: "105% 0" }], "ease-in");
  stage.animate([{ opacity: 1 }, { opacity: 0 }], {
    delay: 3840, duration: 430, fill: "forwards",
  }).onfinish = finish;
}

export function JeanneBattle(props: { enabled: boolean; art: string; title: string }) {
  let stage!: HTMLButtonElement, spread!: HTMLSpanElement, sheet!: HTMLImageElement;
  let previous: string | undefined;
  let skip: (() => void) | undefined;
  createEffect(
    () => [props.art, props.enabled, state.theme] as const,
    ([art, enabled, theme]) => {
      const from = previous;
      previous = art;
      if (!enabled || !from || from === art || document.hidden) return;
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
        spread.style.removeProperty("--jeanne-sheet");
        for (const animation of stage.getAnimations({ subtree: true })) animation.cancel();
        sheet.removeAttribute("src");
      };
      skip = stop;
      document.addEventListener("visibilitychange", stop, { signal });
      window.addEventListener("keydown", e => { if (e.key === "Escape") stop(); }, { signal });
      // Never hold up the new workspace for a slow or unavailable relay.
      stage.style.backgroundImage = "url(" + from + ")";
      stage.hidden = false;
      spread.hidden = true;
      timeout = window.setTimeout(stop, 1500);
      sheet.src = theme === "fate-jeanne" ? ruler : avenger;
      sheet.decode().then(() => {
        if (signal.aborted) return;
        clearTimeout(timeout);
        spread.style.setProperty("--jeanne-sheet", "url(" + sheet.src + ")");
        spread.hidden = false;
        playSpread(stage, stop);
      }).catch(stop);
      return stop;
    },
  );
  return (
    <button type="button" ref={stage} hidden class="jeanne-battle" aria-label="跳过宝具动画" onClick={() => skip?.()}>
      <img ref={sheet} alt="" hidden />
      <span ref={spread} hidden class="jeanne-spread" aria-hidden="true">
        <span class="jeanne-paper" />
        <span class="jeanne-pages">
          <span class="jeanne-verse">
            <span class="jeanne-panel jeanne-oath"><span class="jeanne-ink" /></span>
            <span class="jeanne-panel jeanne-gaze">
              <span class="jeanne-ink"><span class="jeanne-iris" /></span>
            </span>
            <span class="jeanne-panel jeanne-raise"><span class="jeanne-ink" /></span>
            <span class="jeanne-invocation"><span>{props.title}</span></span>
          </span>
          <span class="jeanne-panel jeanne-strike"><span class="jeanne-ink" /></span>
          <span class="jeanne-panel jeanne-guard"><span class="jeanne-ink" /></span>
          <span class="jeanne-panel jeanne-clash"><span class="jeanne-ink" /></span>
          <span class="jeanne-panel jeanne-recoil"><span class="jeanne-ink" /></span>
        </span>
      </span>
    </button>
  );
}
