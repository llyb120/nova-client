import { createEffect, createSignal, For, Show, onSettled } from "solid-js";
import { state, setState } from "../../store";
import { HomeThemePicker } from "../ThemePicker";
import { chapters, archerPoem, paintings, crops } from "./chapters";
import { animate, useMode, nextMode, labels } from "./motion";
import "./home.css";

export default function FateHome(props: { hasRecent: boolean }) {
  const [gallery, setGallery] = createSignal(false);
  const [recent, setRecent] = createSignal(false);
  const mode = useMode();
  const red = () => state.theme === "fate-archer";
  const index = () => (red() ? 5 : (state.fateChapter ?? 0));
  const entry = () =>
    chapters[index()] ?? { key: "archer", latin: "Emiya", alt: "无限剑制，迎风而立的红色背影", poem: archerPoem };
  let film!: HTMLDivElement, art!: HTMLImageElement, canvas!: HTMLCanvasElement;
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
  createEffect(
    () => [index(), mode()] as const,
    ([chapter, setting]) => {
      const animation = animate(canvas, false, setting, async (ctx, signal) => {
        const plane = { x: 0, y: 0, w: 0, h: 0, scale: 0 };
        const wind = chapter === 5 ? await import("./archer") : null;
        const weather = chapter === 5 ? null : await import("./saber");
        if (signal.aborted) return { paint() {} };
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
            ctx.clearRect(0, 0, w, h);
            if (!plane.scale) return;
            if (cloth) cloth.paint(t, w, h);
            else weather?.paintSaber(ctx, plane, chapter, t);
          },
        };
      });
      measure = animation.measure;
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
  return (
    <div
      class={["fate-home", { "fate-gallery": gallery() }]}
      data-scene={entry().key}
      style={{ "--crop": (crops[index()] ?? 83) + "%" }}
    >
      <div ref={film} class="fate-film">
        <img
          ref={art}
          class="fate-art"
          alt={entry().alt}
          src={paintings[index()]}
          draggable={false}
          onLoad={() => measure?.()}
        />
        <div class="fate-cloth" hidden aria-hidden="true" />
        <div class="fate-veil" />
        <canvas ref={canvas} class="fate-weather" aria-hidden="true" />
      </div>
      <div class="fate-controls">
        <HomeThemePicker />
        <button
          type="button"
          onClick={nextMode}
          title="切换工作模式、持续特效和关闭特效"
          aria-label={"特效 · " + labels[mode()]}
        >
          ✧ {labels[mode()]}
        </button>
        <Show when={props.hasRecent}>
          <button type="button" class="fate-history" aria-expanded={recent() ? "true" : "false"} onClick={() => setRecent((v) => !v)}>
            最近会话
          </button>
        </Show>
        <button
          type="button"
          class="fate-expand"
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
      </div>
      <div class="fate-poem">
        <div class="fate-kicker">Fate/stay night</div>
        <h1>{red() ? "Archer" : "Saber"}</h1>
        <div class="fate-name">{entry().latin}</div>
        <div class="fate-verse" aria-live="polite">
          <For each={entry().poem.split("\n\n")}>{(line) => <p>{line}</p>}</For>
        </div>
        <Show when={!red()}>
          <nav aria-label="Saber 五幕">
            <For each={chapters}>
              {(c, i) => (
                <button
                  type="button"
                  title={c.name}
                  aria-pressed={index() === i() ? "true" : "false"}
                  onClick={() =>
                    setState((s) => {
                      s.fateChapter = i();
                    })
                  }
                >
                  {c.short}
                </button>
              )}
            </For>
          </nav>
        </Show>
      </div>
    </div>
  );
}
