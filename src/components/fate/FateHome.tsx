import { isWebStarlinkMode } from "../../starlink/env";
import { onStarlinkReconnected } from "../../starlink/bridge";
import { useMobileDismiss } from "../../starlink/mobileHistory";
import { isMobileViewport } from "../../responsive";
import { lazyTheme, themeModule } from "../../themeAssets";
import { createEffect, createMemo, createSignal, For, Loading, Show, onSettled } from "solid-js";
import { state } from "../../store";
import { JEANNE_DUEL_LABEL } from "../../themes";
import { HomeThemePicker } from "../ThemePicker";
import { fateScene, type FateScene } from "./chapters";
import { animate, useMode, nextMode, labels } from "./motion";
import "./home.css";
import { JeanneBattle, JeanneMenu, JeanneSwitch, JeanneWind } from "./Jeanne";
import "./mobile.css";

const KiritsuguHome = lazyTheme("KiritsuguHome", () => import("./kiritsugu/KiritsuguHome"));

const loadOrnament = themeModule("ornament", () => import("./ornament"));
const loadArcher = themeModule("archer", () => import("./archer"));
const loadLancer = themeModule("lancerHome", () => import("./lancerHome"));
const loadSaber = themeModule("saber", () => import("./saber"));

const isJeanne = (scene: FateScene) => scene.key === "jeanne" || scene.key === "jeanne-alter";

export default function FateHome(props: { hasRecent: boolean }) {
  const [gallery, setGallery] = createSignal(false);
  const [recent, setRecent] = createSignal(false);
  const [dueling, setDueling] = createSignal(false);
  const mode = useMode();
  const entry = createMemo(() => fateScene(state.theme, state.fateChapter));
  const wind = () => mode() === "on" && !gallery() && !dueling();
  const portrait = () => {
    const scene = entry();
    return "portrait" in scene ? scene.portrait : undefined;
  };
  useMobileDismiss(gallery, () => setGallery(false));
  useMobileDismiss(recent, () => setRecent(false));
  let film!: HTMLDivElement, art!: HTMLImageElement, closeup!: HTMLImageElement, canvas!: HTMLCanvasElement, poem!: HTMLDivElement;
  const staticGallery = () => entry().key === "gilgamesh" || entry().key === "assassin" || entry().key === "lancer";
  let introduced = false;
  let measure: (() => void) | undefined;
  onSettled(() => {
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setGallery(false);
        setRecent(false);
      }
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  });
  // A failed decode also invalidates the portrait/cloth that reads this image.
  // Restart both together, and dispose the retry when a different plate wins.
  const [artRevision, setArtRevision] = createSignal(0);
  if (isWebStarlinkMode()) createEffect(() => entry().art, src => {
    let timer: number | undefined;
    const url = new URL(src);
    let count = 0;
    const retry = () => {
      if (art.src !== url.href || !art.isConnected || !art.complete || art.naturalWidth) return;
      // Setting the identical failed URL is a no-op in WebKit.
      url.searchParams.set("theme-retry", String(++count));
      art.src = url.href;
      setArtRevision(v => v + 1);
    };
    const failed = () => { timer = window.setTimeout(retry, 250); };
    art.addEventListener("error", failed, { once: true });
    const off = onStarlinkReconnected(retry);
    return () => {
      clearTimeout(timer);
      off();
      art.removeEventListener("error", failed);
    };
  });
  createEffect(
    () => [entry(), staticGallery() && gallery() ? "off" : mode(), artRevision()] as const,
    ([scene, setting]) => {
      if (scene.key !== "lancer") introduced = false;
      if (scene.key === "kiritsugu" || isJeanne(scene)) return;
      const animation = animate(canvas, false, setting, async (ctx, signal) => {
        if (scene.key === "gilgamesh" || scene.key === "assassin") {
          const { ornament } = await loadOrnament();
          if (signal.aborted) return { paint() {} };
          return ornament(ctx, scene.key, poem, art, signal);
        }
        const plane = { x: 0, y: 0, w: 0, h: 0, scale: 0 };
        const wind = scene.key === "archer" ? await loadArcher() : null;
        const lancer = scene.key === "lancer" ? await loadLancer() : null;
        const weather = "chapter" in scene ? await loadSaber() : null;
        if (signal.aborted) return { paint() {} };
        const surge = lancer ? await lancer.lancerHome(ctx, plane, !introduced, signal) : null;
        if (signal.aborted) return { paint() {} };
        if (surge) introduced = true;
        const cloth = wind?.createWind(film, art, ctx, plane, signal);
        function layout() {
          const cs = getComputedStyle(art),
            w = art.clientWidth,
            h = art.clientHeight;
          const scale = (cs.objectFit === "contain" ? Math.min : Math.max)(w / 1672, h / 941);
          const [px, py] = cs.objectPosition.split(" ").map((x) => parseFloat(x) / 100);
          Object.assign(plane, {
            x: art.offsetLeft + (w - 1672 * scale) * px,
            y: art.offsetTop + (h - 941 * scale) * py,
            w,
            h,
            scale,
          });
          cloth?.layout?.();
        }
        return {
          layout,
          paint(t, w, h) {
            if (surge) return surge(t);
            ctx.clearRect(0, 0, w, h);
            if (!plane.scale) return;
            if (cloth) cloth.paint(t, w, h);
            else if ("chapter" in scene) weather?.paintSaber(ctx, plane, scene.chapter, t);
          },
        };
      });
      measure = setting === "on" ? animation.measure : undefined;
      return () => {
        measure = undefined;
        animation.dispose();
        film.style.transform = "";
      };
    },
  );
  createEffect(gallery, () => {
    measure?.();
  });
  return (<>
    <div
      class={["fate-home", { "fate-gallery": gallery() }]}
      data-scene={entry().key}
      data-motion={mode()}
      style={{ "--crop": entry().crop + "%" }}
    >
      <div ref={film} class="fate-film">
        <img
          ref={art}
          class="fate-art"
          alt={entry().alt}
          src={entry().art}
          decoding="sync"
          draggable={false}
          onLoad={() => measure?.()}
        />
        <div class="fate-cloth" hidden aria-hidden="true" />
        <Show when={isJeanne(entry())}>
          <JeanneWind enabled={wind()} dark={entry().key === "jeanne-alter"} art={art} revision={artRevision()} />
          <Show when={isMobileViewport()}>
            <div class="jeanne-closeup" aria-hidden="true">
              <img ref={closeup} alt="" src={portrait()} draggable={false} />
              <JeanneWind enabled={wind()} dark={entry().key === "jeanne-alter"} art={closeup} closeup />
            </div>
          </Show>
        </Show>
        <div class="fate-veil" />
        <canvas ref={canvas} class="fate-weather" aria-hidden="true" />
      </div>
      <Show when={entry().key === "kiritsugu"}>
        <Loading><KiritsuguHome cover={entry().art} enabled={mode() === "on"} /></Loading>
      </Show>
      <div class="fate-controls">
        <Show when={entry().key === "kiritsugu"}>
          <span class="kiri-brand">Fate<i>/</i>Zero</span>
        </Show>
        <Show when={isJeanne(entry()) || (isMobileViewport() && entry().key !== "kiritsugu")} fallback={<HomeThemePicker />}>
          <JeanneMenu label={isJeanne(entry()) ? JEANNE_DUEL_LABEL : entry().role} onOpen={() => setRecent(false)} />
        </Show>
        <button
          type="button"
          class="fate-motion"
          aria-label={labels[mode()]}
          aria-pressed={mode() === "on" ? "true" : "false"}
          onClick={nextMode}
          title={mode() === "on" ? "关闭特效" : "开启特效"}
        >
          <span>✧ <span>{labels[mode()]}</span></span>
        </button>
        <Show when={props.hasRecent}>
          <button type="button" class="fate-history" aria-label="最近会话" aria-expanded={recent() ? "true" : "false"} onClick={() => setRecent((v) => !v)}>
            <Show when={entry().key === "kiritsugu" || isMobileViewport()}>
              <svg aria-hidden="true" width="16" height="16" viewBox="0 0 24 24" stroke="currentColor" fill="none" stroke-width="1.6">
                <path d="M3 5v6h6M3 11a9 9 0 1 1 2 7M12 6v7l4 2" />
              </svg>
            </Show>
            <Show when={!isMobileViewport() || entry().key === "kiritsugu"}>最近会话</Show>
          </button>
        </Show>
        <button
          type="button"
          class="fate-expand"
          aria-label={gallery() ? "退出原画" : "欣赏原画"}
          aria-pressed={gallery() ? "true" : "false"}
          title={gallery() ? "退出原画" : "欣赏原画"}
          onClick={() => {
            setRecent(false);
            setGallery((v) => !v);
          }}
        >
          <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4">
            <path d="M1 6V1h5m4 0h5v5m0 4v5h-5m-4 0H1v-5" />
          </svg>
        </button>
        <Show when={isJeanne(entry())}><JeanneSwitch /></Show>
      </div>
      <div ref={poem} class="fate-poem">
        <div class="fate-kicker">Fate/stay night</div>
        <h1>{entry().role}</h1>
        <div class="fate-name">{entry().latin}</div>
        <div class="fate-verse" aria-live="polite">
          <For each={entry().poem.split("\n\n")}>{(line, index) => (
            <p>
              {line}
              <Show when={entry().key === "assassin" && index() === 0}><span class="fate-seal">燕返</span></Show>
              <Show when={entry().key === "lancer" && index() === 0}><span class="fate-invocation">Gáe Bolg</span></Show>
            </p>
          )}</For>
        </div>
      </div>
    </div>
    {/* The battle spans the entire workspace even when the keyboard or
        attachments have reduced the space available to the painting. */}
    <Show when={isJeanne(entry())}>
      <JeanneBattle enabled={mode() === "on" && !gallery()} art={entry().art} title={entry().poem}
        playing={dueling()} onPlaying={setDueling} />
    </Show>
  </>);
}
