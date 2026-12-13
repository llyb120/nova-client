import { createEffect, createSignal, For, onCleanup, onSettled, Show, untrack } from "solid-js";
import { showToast, state, toggleSteinsGate } from "../store";
import { createDuet } from "../steinsDuet";
import { getThemeMeta, isSteinsTheme, STEINS_TITLES, type SteinsTheme } from "../themes";
import { HomeThemePicker } from "./ThemePicker";
import { IconCompress, IconEye, IconPause, IconPlay } from "./icons";
import "./SteinsHome.css";

const lines = {
  "steins-alpha": {
    script: "Mozart", part: "I  /  MOZART", reading: "0.571024",
    first: "在这条世界线上，她还会回过头来，", second: "对追赶她的萨列里喊一声「真帆前辈」。",
  },
  "steins-beta": {
    script: "Salieri", part: "II  /  SALIERI", reading: "1.129848",
    first: "Amadeus 又喊了她一声「前辈」。", second: "可莫扎特，已不在这条世界线上。",
  },
  "steins-gate": {
    script: "Duetto", part: "CODA  /  DUETTO", reading: "1.048596",
    first: "这一次，莫扎特不必留下遗作。", second: "萨列里也能写下自己的乐章。",
  },
};

const worldline = (): SteinsTheme => isSteinsTheme(state.theme) ? state.theme : "steins-alpha";
const line = () => lines[worldline()];
const filaments = [
  "M10 1C-1 1-1 31 10 31S21 1 10 1Z", "M4 8 11 1V31M4 31H17",
  "M2 8C2-3 18-1 18 8C18 15 2 20 2 31H18", "M2 4Q15-4 18 6Q20 14 9 15C22 12 22 36 2 29",
  "M15 31V1L1 22H19", "M17 1H4L3 14C20 7 23 31 10 31Q4 31 1 27",
  "M16 2C2-3-6 31 10 31C22 31 20 6 3 17", "M1 2H19Q3 26 6 31",
  "M10 1C21 1 20 14 10 15C-2 16-1 31 10 31C22 31 21 17 10 15C1 14-1 1 10 1Z",
  "M3 30C18 35 26 1 10 1C-1 1-1 24 17 15",
];

const TUBE_SLOTS = [0, 1, 2, 3, 4, 5, 6] as const;

type DustMote = {
  size: number;
  left: string;
  top: string;
  duration: string;
  delay: string;
  dx: string;
  dy: string;
  cool: boolean;
};

/** 复刻原稿人物重绘版的光尘分布：避开人物面部区域，纯合成层位移与淡入淡出。 */
const DUST_MOTES: DustMote[] = (() => {
  const motes: DustMote[] = [];
  for (let i = 0; i < 24; i++) {
    const x = 40 + (i * 23) % 54;
    const y = 7 + (i * 67) % 87;
    if (x > 49 && x < 87 && y > 26 && y < 77) continue;
    const p = (i * 137.508) % 360;
    motes.push({
      size: i % 4 === 0 ? 2 : 3,
      left: `${x}%`,
      top: `${y}%`,
      duration: `${6 + (i % 8)}s`,
      delay: `${-(i * 1.45).toFixed(2)}s`,
      dx: `${(Math.cos(p) * 80).toFixed(1)}px`,
      dy: `${(-46 - Math.abs(Math.sin(p) * 58)).toFixed(1)}px`,
      cool: x > 68,
    });
  }
  return motes;
})();

/** 对齐单人插画中固有的 5 处星辉坐标（2200 × 1000 坐标系），自然避开面部。 */
const SOLO_GLINTS = [
  { left: "49.91%", top: "26.6%", size: "2.2%", duration: "4.3s", delay: "-0.9s", cool: false },
  { left: "48.82%", top: "58.8%", size: "2.0%", duration: "5.2s", delay: "-2.4s", cool: false },
  { left: "52.82%", top: "74.0%", size: "2.3%", duration: "4.6s", delay: "-1.6s", cool: false },
  { left: "77.64%", top: "58.8%", size: "3.0%", duration: "3.8s", delay: "-0.4s", cool: false },
  { left: "85.09%", top: "85.4%", size: "2.4%", duration: "4.9s", delay: "-3.1s", cool: false },
] as const;

/** 对齐二重奏总谱 staves.svg 中 5 处星芒坐标，使用独立小合成层微闪，避免整幅 SVG 逐帧重绘。 */
const DUET_GLINTS = [
  { left: "54.32%", top: "72.8%", size: "2.3%", duration: "3.9s", delay: "-0.6s", cool: false },
  { left: "58.86%", top: "60.2%", size: "2.2%", duration: "4.9s", delay: "-2.1s", cool: false },
  { left: "85.00%", top: "53.5%", size: "2.5%", duration: "4.3s", delay: "-1.4s", cool: true },
  { left: "75.05%", top: "92.5%", size: "1.6%", duration: "5.3s", delay: "-3.2s", cool: false },
  { left: "82.27%", top: "73.0%", size: "2.3%", duration: "4.1s", delay: "-2.7s", cool: true },
] as const;

const CHAT_MOTES = [
  { left: "22%", top: "82%", duration: "6.8s", delay: "-1.2s", dx: "16px", dy: "-34px", cool: false },
  { left: "56%", top: "80%", duration: "7.5s", delay: "-3.1s", dx: "-14px", dy: "-36px", cool: true },
  { left: "82%", top: "78%", duration: "7.1s", delay: "-4.6s", dx: "12px", dy: "-32px", cool: true },
] as const;

/** 原稿比例的不等高声波音柱。 */
const WAVE_BARS = [
  { h: 7, d: 0 },
  { h: 13, d: -0.14 },
  { h: 19, d: -0.28 },
  { h: 10, d: -0.42 },
  { h: 17, d: -0.56 },
  { h: 21, d: -0.7 },
  { h: 11, d: -0.84 },
] as const;

/** 外环 60 刻度（紧凑 864×864 坐标，圆心 432,432），整张 SVG 仅做 GPU 旋转合成，零逐帧重绘。 */
const CLOCK_TICKS = Array.from({ length: 60 }, (_, i) => {
  const angle = (i * 6 - 90) * Math.PI / 180;
  const major = i % 5 === 0;
  const r1 = major ? 393 : 399;
  const r2 = 407;
  return {
    x1: +(432 + Math.cos(angle) * r1).toFixed(1),
    y1: +(432 + Math.sin(angle) * r1).toFixed(1),
    x2: +(432 + Math.cos(angle) * r2).toFixed(1),
    y2: +(432 + Math.sin(angle) * r2).toFixed(1),
    major,
  };
});

/** 跨组件共享的首页动效/演奏/休眠状态，由各自组件按生命周期维护。 */
const [still, setStill] = createSignal(false);
const [scoring, setScoring] = createSignal(false);
const [asleep, setAsleep] = createSignal(typeof document !== "undefined" && document.hidden);
const [reducedMotion, setReducedMotion] = createSignal(
  typeof window !== "undefined" && window.matchMedia("(prefers-reduced-motion: reduce)").matches,
);

function useMotionEnvironment() {
  onSettled(() => {
    const mq = window.matchMedia("(prefers-reduced-motion: reduce)");
    const syncMotion = () => setReducedMotion(mq.matches);
    const syncHidden = () => setAsleep(document.hidden);
    syncMotion();
    syncHidden();
    mq.addEventListener("change", syncMotion);
    document.addEventListener("visibilitychange", syncHidden);
    return () => {
      mq.removeEventListener("change", syncMotion);
      document.removeEventListener("visibilitychange", syncHidden);
    };
  });
}

function parseReading(reading: string): number[] {
  return reading.replace(".", "").split("").map(d => Number(d) || 0);
}

/** 独立紧凑双环钟面 SVG：元素级 rotate 走 GPU 合成层，对齐三套底图共用圆心 (1524, 434)。 */
function SteinsClockwork() {
  return (
    <div class="sg-clockwork" aria-hidden="true">
      <svg class="sg-clock-outer" viewBox="0 0 864 864" fill="none">
        <circle cx="432" cy="432" r="408" stroke="currentColor" stroke-width="0.9" stroke-opacity="0.32" />
        <circle cx="432" cy="432" r="424" stroke="currentColor" stroke-width="1.4" stroke-opacity="0.46"
          stroke-dasharray="118 2546" stroke-linecap="round" />
        <circle cx="432" cy="432" r="424" stroke="currentColor" stroke-width="1" stroke-opacity="0.24"
          stroke-dasharray="56 2608" stroke-dashoffset="-1332" stroke-linecap="round" />
        <g stroke="currentColor" stroke-linecap="round">
          <For each={CLOCK_TICKS}>
            {tick => (
              <line
                x1={tick.x1}
                y1={tick.y1}
                x2={tick.x2}
                y2={tick.y2}
                stroke-width={tick.major ? 1.5 : 0.8}
                stroke-opacity={tick.major ? 0.42 : 0.2}
              />
            )}
          </For>
        </g>
      </svg>
      <svg class="sg-clock-inner" viewBox="0 0 560 560" fill="none">
        <circle cx="280" cy="280" r="272" stroke="currentColor" stroke-width="1" stroke-opacity="0.28"
          stroke-dasharray="5 12" />
        <circle cx="280" cy="280" r="218" stroke="currentColor" stroke-width="0.8" stroke-opacity="0.2"
          stroke-dasharray="28 38" />
        <path d="M280 2l3.5 6-3.5 6-3.5-6zM280 546l3.5 6-3.5 6-3.5-6zM2 280l6-3.5 6 3.5-6 3.5zM546 280l6-3.5 6 3.5-6 3.5z"
          fill="currentColor" fill-opacity="0.46" />
      </svg>
    </div>
  );
}

export function SteinsArt() {
  const [clean, setClean] = createSignal(false);
  const [prevTheme, setPrevTheme] = createSignal<SteinsTheme | null>(null);
  const motionLabel = () => still() ? "继续特效" : "暂停特效";
  const cleanLabel = () => clean() ? "返回工作区" : "只看插画";
  const glints = () => state.theme === "steins-gate" ? DUET_GLINTS : SOLO_GLINTS;

  useMotionEnvironment();

  // 无流光的世界线画幅平滑交叉淡出：仅复用上一条已显示过的世界线，不预加载未访问资源。
  let fadeTimer: number | undefined;
  let lastTheme: SteinsTheme | undefined;
  createEffect(worldline, next => {
    const prev = lastTheme;
    lastTheme = next;
    if (!prev || prev === next) return;
    if (fadeTimer !== undefined) window.clearTimeout(fadeTimer);
    if (untrack(still) || untrack(reducedMotion) || document.hidden) {
      setPrevTheme(null);
      return;
    }
    setPrevTheme(prev);
    fadeTimer = window.setTimeout(() => {
      fadeTimer = undefined;
      setPrevTheme(null);
    }, 390);
  });

  // 纯画面模式下支持按 Esc 快速返回工作区。
  onSettled(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && untrack(clean)) setClean(false);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  });

  onCleanup(() => {
    if (fadeTimer !== undefined) window.clearTimeout(fadeTimer);
    setStill(false);
    setScoring(false);
  });

  return (
    <>
      <div
        class={{
          "sg-scene": true,
          "is-asleep": asleep(),
          "is-scoring": scoring(),
          "is-clean": clean(),
        }}
        aria-hidden="true"
        onClick={() => { if (clean()) setClean(false); }}
      >
        <div class="sg-frame">
          <Show when={state.theme === "steins-gate"}><div class="sg-coda-aura" /></Show>
          <SteinsClockwork />
          <Show when={state.theme === "steins-gate"}>
            <div class="sg-duo" />
            <div class="sg-staves" />
          </Show>
          <div class="sg-glints">
            <For each={glints()}>
              {glint => (
                <i
                  class={{ "sg-glint": true, "is-cool": glint.cool }}
                  style={{
                    left: glint.left,
                    top: glint.top,
                    width: glint.size,
                    "--sg-dur": glint.duration,
                    "--sg-delay": glint.delay,
                  }}
                />
              )}
            </For>
          </div>
          <div class="sg-pulse" />
          <div class="sg-dust">
            <For each={DUST_MOTES}>
              {mote => (
                <i
                  class={{ "sg-mote": true, "is-cool": mote.cool }}
                  style={{
                    width: `${mote.size}px`,
                    height: `${mote.size}px`,
                    left: mote.left,
                    top: mote.top,
                    "--duration": mote.duration,
                    "--delay": mote.delay,
                    "--dx": mote.dx,
                    "--dy": mote.dy,
                  }}
                />
              )}
            </For>
          </div>
          <i class="sg-runner" /><i class="sg-runner sg-echo" />
        </div>
        <Show when={prevTheme()}>
          {prev => (
            <div class="sg-prev-frame" data-prev-theme={prev()}>
              <Show when={prev() === "steins-gate"}><div class="sg-duo" /></Show>
            </div>
          )}
        </Show>
      </div>
      <div class="sg-art-tools">
        <button type="button" class="sg-still" title={motionLabel()} aria-label={motionLabel()}
          aria-pressed={still() ? "true" : "false"} onClick={() => setStill(!still())}>
          <Show when={still()} fallback={<IconPause />}><IconPlay /></Show>
        </button>
        <button type="button" class="sg-clean" title={cleanLabel()} aria-label={cleanLabel()}
          aria-pressed={clean() ? "true" : "false"} onClick={() => setClean(!clean())}>
          <Show when={clean()} fallback={<IconEye />}><IconCompress /></Show>
        </button>
      </div>
    </>
  );
}

function scrambleDigits(target: number[], locked: number): number[] {
  return target.map((digit, index) => (index < locked ? digit : Math.floor(Math.random() * 10)));
}

function NixieReading() {
  const [digits, setDigits] = createSignal<number[]>(parseReading(untrack(() => line().reading)));
  const [changing, setChanging] = createSignal(false);
  const [lockedCount, setLockedCount] = createSignal(7);
  let last = "";
  let timer: number | undefined;

  const snapTo = (target: string) => {
    if (timer !== undefined) {
      window.clearInterval(timer);
      timer = undefined;
    }
    setDigits(parseReading(target));
    setLockedCount(7);
    setChanging(false);
  };

  createEffect(
    () => [line().reading, still(), reducedMotion(), asleep()] as const,
    ([target, isStill, isReduced, isAsleep]) => {
      if (!last) {
        last = target;
        snapTo(target);
        return;
      }
      if (isStill || isReduced || isAsleep) {
        last = target;
        snapTo(target);
        return;
      }
      if (target === last) return;
      last = target;
      if (timer !== undefined) window.clearInterval(timer);
      const goal = parseReading(target);
      let step = 0;
      setChanging(true);
      setLockedCount(0);
      setDigits(scrambleDigits(goal, 0));
      timer = window.setInterval(() => {
        step += 1;
        const locked = Math.max(0, step - 3);
        if (locked >= 7) {
          snapTo(target);
          return;
        }
        setLockedCount(locked);
        setDigits(scrambleDigits(goal, locked));
      }, 45);
    },
  );
  onCleanup(() => { if (timer !== undefined) window.clearInterval(timer); });

  return (
    <span class={{ "sg-tubes": true, "is-changing": changing() }} aria-hidden="true">
      <For each={TUBE_SLOTS}>
        {slot => (
          <>
            <Show when={slot === 1}><span class="point" /></Show>
            <span
              class={{
                "sg-tube": true,
                "is-scrambling": changing() && slot >= lockedCount(),
                "is-just-locked": changing() && slot === lockedCount() - 1,
              }}
            >
              <i />
              <svg viewBox="-1 -1 22 34" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round">
                <path d={filaments[digits()[slot] ?? 0]} />
              </svg>
            </span>
          </>
        )}
      </For>
      <span class="unit">%</span>
    </span>
  );
}

/** 对话中只显示当前读数，世界线切换留在首页。 */
export function SteinsChatHeader() {
  const meta = () => getThemeMeta(worldline());
  useMotionEnvironment();
  return (
    <div class={{ "sg-chat-header": true, "is-asleep": asleep() }}>
      <i class="sg-chat-spark" aria-hidden="true" />
      <div class="sg-chat-portrait" aria-hidden="true">
        <div class="sg-chat-clock">
          <Show when={state.theme === "steins-gate"}><div class="sg-duo" /></Show>
          <div class="sg-chat-pulse" />
        </div>
        <div class="sg-chat-dust">
          <For each={CHAT_MOTES}>
            {mote => (
              <i
                class={{ "sg-mote": true, "is-cool": mote.cool }}
                style={{
                  width: "2px",
                  height: "2px",
                  left: mote.left,
                  top: mote.top,
                  "--duration": mote.duration,
                  "--delay": mote.delay,
                  "--dx": mote.dx,
                  "--dy": mote.dy,
                }}
              />
            )}
          </For>
        </div>
      </div>
      <div class="sg-chat-title">
        <small>{worldline() === "steins-gate" ? "STEINS GATE" : meta().shortLabel}  /  {line().part}</small>
        <strong>{meta().title}</strong>
      </div>
      <span class="sg-chat-sign" aria-hidden="true">{line().script}</span>
      <div class="sg-chat-meter" role="img" aria-label={`世界线变动率 ${line().reading}%`}>
        <NixieReading />
      </div>
    </div>
  );
}

function DivergenceMeter() {
  const label = () => `世界线变动率 ${line().reading}% · ${worldline() === "steins-gate" ? "回到原世界线" : "改变世界线"}`;
  return (
    <button type="button" class="sg-meter" title={label()} aria-label={label()} onClick={toggleSteinsGate}>
      <span>世界线变动率 <small>DIVERGENCE <i class="sg-swap" aria-hidden="true">⇄</i></small></span>
      <NixieReading />
    </button>
  );
}

function DuetPlayer() {
  const [playing, setPlaying] = createSignal(false);
  const [sounding, setSounding] = createSignal(false);
  const label = () => `${playing() ? "暂停" : "播放"}《未完成的二重奏》`;
  let player: ReturnType<typeof createDuet> | undefined;

  function handleSounding(active: boolean) {
    setSounding(active);
    setScoring(active);
  }

  function audioError() {
    player?.dispose();
    player = undefined;
    setPlaying(false);
    handleSounding(false);
    showToast("无法播放《未完成的二重奏》，请检查音频设备");
  }

  function toggle() {
    try {
      player ??= createDuet(audioError, handleSounding);
      player.mix(worldline());
      player.play(!playing());
      setPlaying(!playing());
    } catch { audioError(); }
  }

  createEffect(worldline, theme => { player?.mix(theme); });
  onCleanup(() => {
    setScoring(false);
    player?.dispose();
  });

  return (
    <button
      type="button"
      class={{ "sg-music": true, "is-sounding": sounding() }}
      title={label()}
      aria-label={label()}
      aria-pressed={playing() ? "true" : "false"}
      onClick={toggle}
    >
      <span class="sg-disc">
        <Show when={playing()} fallback={<IconPlay size={14} />}><IconPause size={14} /></Show>
      </span>
      <span class="sg-track">未完成的二重奏<small>{line().part}</small></span>
      <Show when={sounding()}>
        <span class="sg-wave" aria-hidden="true">
          <For each={WAVE_BARS}>
            {bar => <i style={{ "--h": `${bar.h}px`, "--d": `${bar.d}s` }} />}
          </For>
        </span>
      </Show>
    </button>
  );
}

export function SteinsIntro() {
  const title = () => STEINS_TITLES[worldline()];
  const [entering, setEntering] = createSignal(false);
  let enterTimer: number | undefined;
  let lastTheme: SteinsTheme | undefined;

  createEffect(worldline, next => {
    const prev = lastTheme;
    lastTheme = next;
    if (!prev || prev === next) return;
    if (enterTimer !== undefined) window.clearTimeout(enterTimer);
    if (untrack(still) || untrack(reducedMotion) || document.hidden) {
      setEntering(false);
      return;
    }
    setEntering(false);
    queueMicrotask(() => setEntering(true));
    enterTimer = window.setTimeout(() => {
      enterTimer = undefined;
      setEntering(false);
    }, 420);
  });
  onCleanup(() => { if (enterTimer !== undefined) window.clearTimeout(enterTimer); });

  return (
    <div class={{ "sg-intro": true, "is-entering": entering() }}>
      <div class="sg-kicker">{title().subject}<small>{getThemeMeta(worldline()).eyebrow}</small></div>
      <h1>{title().movement}<span aria-hidden="true">{line().script}</span></h1>
      <p>{line().first}<br />{line().second}</p>
      <div class="sg-controls">
        <HomeThemePicker />
        <DivergenceMeter />
        <DuetPlayer />
      </div>
    </div>
  );
}
