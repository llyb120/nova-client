import { createSignal, createEffect, Show } from "solid-js";
import { visibleSky } from "./SkyBackdrop";
import { HomeThemePicker } from "./ThemePicker";
import "./StarAtlas.css";

const clock = (time: number) => new Date(time).toLocaleTimeString("zh-CN", {
  hour: "2-digit", minute: "2-digit", hour12: false,
});

function hours(value: number) {
  const minutes = Math.round(value * 60) % 1440;
  return Math.floor(minutes / 60) + "ʰ " + String(minutes % 60).padStart(2, "0") + "ᵐ";
}

/** 观星只隐去工作区，保留草稿、附件和控件实例，不改变星图的视场或时间。 */
export function StarAtlasView() {
  const [open, setOpen] = createSignal(false);
  const [pointer, setPointer] = createSignal<{ x: number; y: number }>();
  const hovered = () => {
    const at = pointer();
    if (!at) return;
    let limit = 1;
    let nearest;
    for (const star of visibleSky()?.stars ?? []) {
      // 亮星的光晕更大。在密集星区按各自的显示大小比较，仍可精确指向相邻的暗星。
      const radius = Math.max(3, 12 - 2 * Math.max(0, star.mag));
      const distance = ((star.x - at.x) ** 2 + (star.y - at.y) ** 2) / (radius * radius);
      if (distance < limit) { nearest = star; limit = distance; }
    }
    return nearest;
  };
  createEffect(open, active => {
    if (!active) return;
    const close = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.defaultPrevented) setOpen(false);
    };
    window.addEventListener("keydown", close);
    return () => window.removeEventListener("keydown", close);
  });
  return (
    <div class={["atlas-view", { "is-open": open() }]}>
      <div
        class="atlas-field" aria-hidden="true"
        onPointerMove={event => setPointer({ x: event.clientX, y: event.clientY })}
        onPointerLeave={() => setPointer(undefined)}
      >
        <Show when={hovered()} keyed>
          {star => (
            <>
              <Show when={open() && star.figure}>
                {figure => (
                  <svg class="atlas-outline">
                    <path d={figure().path} fill="none" stroke="currentColor" stroke-width="1.25" />
                  </svg>
                )}
              </Show>
              <div class="atlas-target" style={{ left: star.x + "px", top: star.y + "px" }}>
                <div class={["atlas-caption", { "on-left": star.x > window.innerWidth - 280 }]}
                  style={{ top: Math.max(66 - star.y, Math.min(0, window.innerHeight - star.y - 20)) + "px" }}>
                  <span>{star.name}</span>
                  <Show when={open()}><small>{star.figure ? star.figure.name + " · " : ""}视星等 {star.mag.toFixed(2)}</small></Show>
                </div>
              </div>
            </>
          )}
        </Show>
      </div>
      <button type="button" class="atlas-toggle" aria-pressed={open() ? "true" : "false"}
        onClick={() => setOpen(!open())} title={open() ? "按 Esc 返回工作区" : "展开当前赤道星图"}>
        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true">
          <circle cx="12" cy="12" r="8.6"/>
          <path d="M12 1v4m0 14v4M1 12h4m14 0h4M14.7 6.6l-1 7.1-6.4 3.7 2.9-7.1z"/>
        </svg>
        {open() ? "退出观星" : "观星"}
        <Show when={visibleSky()}>{frame => <time>{clock(frame().time)}</time>}</Show>
      </button>
      <Show when={open() && visibleSky()}>{frame => (
        <div class="atlas-coordinates">
          <span>赤道星图</span>
          <span>中心赤经 {hours(frame().centerHours)}</span>
          <span>赤纬 +{frame().centerDec}°</span>
          <span>格林尼治恒星时</span>
        </div>
      )}</Show>
    </div>
  );
}

// 刻度是静态路径。旋转的时环和星座由全局星图绘制，输入时不触发重绘。
const ticks = Array.from({ length: 101 }, (_, i) => {
  const angle = (i - 50) * Math.PI / 180;
  const length = i % 10 === 0 ? 10 : i % 5 === 0 ? 6 : 3;
  const point = (r: number) => `${(r * Math.sin(angle)).toFixed(2)} ${(290 - r * Math.cos(angle)).toFixed(2)}`;
  return `M${point(272)}L${point(272 - length)}`;
}).join("");

export function StarAtlasIntro() {
  return (
    <header class="atlas-intro">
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
