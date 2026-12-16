import { createSignal, For, onSettled } from "solid-js";
import { atlasLayout } from "../canvasTranscript/starMap";
import { WINDOW_RESIZE_SETTLE_MS } from "../windowResize";
import { HomeThemePicker } from "./ThemePicker";
import "./StarAtlas.css";

// 刻度是静态路径。旋转的时环和星座由全局星图绘制，输入时不触发重绘。
const ticks = Array.from({ length: 101 }, (_, i) => {
  const angle = (i - 50) * Math.PI / 180;
  const length = i % 10 === 0 ? 10 : i % 5 === 0 ? 6 : 3;
  const point = (r: number) => `${(r * Math.sin(angle)).toFixed(2)} ${(290 - r * Math.cos(angle)).toFixed(2)}`;
  return `M${point(272)}L${point(272 - length)}`;
}).join("");

export function StarAtlasIntro() {
  const layout = () => atlasLayout(window.innerWidth, window.innerHeight).flatMap(p => p.points);
  const [stars, setStars] = createSignal(layout());
  onSettled(() => {
    let timer: number | undefined;
    const resize = () => {
      window.clearTimeout(timer);
      timer = window.setTimeout(() => setStars(layout()), WINDOW_RESIZE_SETTLE_MS + 40);
    };
    window.addEventListener("resize", resize);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener("resize", resize);
    };
  });
  return (
    <header class="atlas-intro">
      <div class="atlas-stars" aria-hidden="true">
        <For each={stars()}>
          {star => (
            <span
              class="atlas-star"
              style={{ left: star.x + "px", top: star.y + "px" }}
              data-name={star.name}
            />
          )}
        </For>
      </div>
      <HomeThemePicker />
      <h1 aria-label="Nova">
        <svg viewBox="-240 0 480 128" fill="none" aria-hidden="true">
          <defs>
            <linearGradient id="atlas-rim" gradientUnits="userSpaceOnUse" x1="-232" x2="232">
              <stop stop-color="currentColor" stop-opacity="0" />
              <stop offset=".5" stop-color="currentColor" />
              <stop offset="1" stop-color="currentColor" stop-opacity="0" />
            </linearGradient>
          </defs>
          <g stroke="url(#atlas-rim)" stroke-width=".85">
            <path d="M-222 121 A279 279 0 0 1 222 121 M-209 137 A259 259 0 0 1 209 137" opacity=".6" />
            <path d={ticks} />
            <path d="M-234 90H-151 M151 90H234" />
          </g>
          <path d="M0 0 L3 11 L0 30 L-3 11Z M-151 87L-144 90L-151 93L-158 90Z M151 87L144 90L151 93L158 90Z" fill="currentColor" />
          {/* 罗马体字标，O 中的星芒与轨道同心。 */}
          <g fill="#f3efe2" fill-rule="evenodd">
            <path d="M-132 60H-119L-76 109V70Q-76 61-84 61V60H-65V61Q-73 61-73 70V121H-75L-122 68V110Q-122 119-114 119V120H-133V119Q-125 119-125 110V67Q-125 61-132 61Z" />
            <path d="M-31 59A31 31 0 1 1-31 121A31 31 0 1 1-31 59 M-32 61.3C-62 61.3-59 118.7-30 118.7C0 118.7-3 61.3-32 61.3Z" />
            <path d="M9 60H33V61Q24 61 27 68L45 109L61 68Q64 61 55 61V60H74V61Q67 61 64 69L43 121H41L18 69Q15 61 9 61Z" />
            <path d="M68 120V119Q75 119 78 111L100 59H102L125 112Q128 119 134 119V120H110V119Q119 119 116 112L111 100H86L81 112Q78 119 87 119V120Z M87 97H110L98 70Z" />
          </g>
          <g transform="translate(-31 90)" fill="currentColor">
            <ellipse rx="45" ry="10" transform="rotate(-24)" fill="none" stroke="currentColor" stroke-width=".85" />
            <circle cx="37" cy="-11.7" r="2" />
            <path class="atlas-pole" d="M0-23Q1-2 16 0Q1 2 0 23Q-1 2-16 0Q-1-2 0-23M-8-8L0-2L8-8L2 0L8 8L0 2L-8 8L-2 0Z" />
          </g>
        </svg>
      </h1>
      <p>让想法，从这里开始。</p>
    </header>
  );
}
