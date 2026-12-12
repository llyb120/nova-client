import { createEffect, createSignal, For, onCleanup, Show } from "solid-js";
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

export function SteinsArt() {
  const [still, setStill] = createSignal(false);
  const [clean, setClean] = createSignal(false);
  const motionLabel = () => still() ? "继续特效" : "暂停特效";
  const cleanLabel = () => clean() ? "返回工作区" : "只看插画";
  return (
    <>
      <div class="sg-scene" aria-hidden="true">
        <div class="sg-frame">
          <Show when={state.theme === "steins-gate"}><div class="sg-duo" /><div class="sg-staves" /></Show>
          <div class="sg-pulse" />
          <i class="sg-runner" /><i class="sg-runner sg-echo" />
        </div>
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

function scrambleReading(target: string, progress: number): string {
  const reveal = Math.floor(progress * target.length);
  return target.split("").map((digit, index) => {
    if (digit === "." || index < reveal) return digit;
    return String(Math.floor(Math.random() * 10));
  }).join("");
}

function NixieReading() {
  const [display, setDisplay] = createSignal("");
  const [changing, setChanging] = createSignal(false);
  let last = "";
  let timer: number | undefined;
  createEffect(() => line().reading, target => {
    if (!last) {
      last = target;
      setDisplay(target);
      return;
    }
    if (target === last) return;
    last = target;
    if (timer !== undefined) window.clearInterval(timer);
    let step = 0;
    setChanging(true);
    setDisplay(scrambleReading(target, 0));
    timer = window.setInterval(() => {
      step += 1;
      if (step >= 10) {
        if (timer !== undefined) window.clearInterval(timer);
        timer = undefined;
        setDisplay(target);
        setChanging(false);
        return;
      }
      setDisplay(scrambleReading(target, step / 10));
    }, 42);
  });
  onCleanup(() => { if (timer !== undefined) window.clearInterval(timer); });
  return (
    <span class={{ "sg-tubes": true, "is-changing": changing() }} aria-hidden="true">
      <For each={display().split("")}>
        {digit => digit === "." ? <span class="point" /> : (
          <span class="sg-tube">
            <i />
            <svg viewBox="-1 -1 22 34" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round">
              <path d={filaments[Number(digit)]} />
            </svg>
          </span>
        )}
      </For>
      <span class="unit">%</span>
    </span>
  );
}

/** 对话中只显示当前读数，世界线切换留在首页。 */
export function SteinsChatHeader() {
  const meta = () => getThemeMeta(worldline());
  return (
    <div class="sg-chat-header">
      <div class="sg-chat-portrait" aria-hidden="true">
        <div class="sg-chat-clock">
          <Show when={state.theme === "steins-gate"}><div class="sg-duo" /></Show>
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
      <span>世界线变动率 <small>DIVERGENCE ⇄</small></span>
      <NixieReading />
    </button>
  );
}

function DuetPlayer() {
  const [playing, setPlaying] = createSignal(false);
  const [sounding, setSounding] = createSignal(false);
  const label = () => `${playing() ? "暂停" : "播放"}《未完成的二重奏》`;
  let player: ReturnType<typeof createDuet> | undefined;
  function audioError() {
    player?.dispose();
    player = undefined;
    setPlaying(false);
    setSounding(false);
    showToast("无法播放《未完成的二重奏》，请检查音频设备");
  }
  function toggle() {
    try {
      player ??= createDuet(audioError, setSounding);
      player.mix(worldline());
      player.play(!playing());
      setPlaying(!playing());
    } catch { audioError(); }
  }
  createEffect(worldline, theme => { player?.mix(theme); });
  onCleanup(() => player?.dispose());
  return (
    <button type="button" class="sg-music" title={label()} aria-label={label()} aria-pressed={playing() ? "true" : "false"} onClick={toggle}>
      <span class="sg-disc">
        <Show when={playing()} fallback={<IconPlay size={14} />}><IconPause size={14} /></Show>
        <Show when={sounding()}><span class="sg-wave" aria-hidden="true"><i /><i /><i /><i /><i /></span></Show>
      </span>
      <span class="sg-track">未完成的二重奏<small>{line().part}</small></span>
    </button>
  );
}

export function SteinsIntro() {
  const title = () => STEINS_TITLES[worldline()];
  return (
    <div class="sg-intro">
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
