import { lazyTheme } from "../../../themeAssets";
import { createEffect, createSignal, For, Loading, onSettled, Show, untrack } from "solid-js";
import { chapterAt, names, starts, subtitles, wipes } from "./timing";
import { mountPlayer } from "./player";
import { isFinishedAt, rates, readKiritsuguPrefs, writeKiritsuguPrefs } from "./prefs";
import "./kiritsugu.css";

const Reader = lazyTheme("Reader", () => import("./Reader"));
const clock = (t: number) => "0:" + String(Math.floor(t)).padStart(2, "0");
const scenes = [
  new URL("../../../assets/fate/kiritsugu/castle.webp", import.meta.url).href,
  new URL("../../../assets/fate/kiritsugu/geas.webp", import.meta.url).href,
  new URL("../../../assets/fate/kiritsugu/grail.webp", import.meta.url).href,
  new URL("../../../assets/fate/kiritsugu/command.webp", import.meta.url).href,
  new URL("../../../assets/fate/kiritsugu/rescue.webp", import.meta.url).href,
  new URL("../../../assets/fate/kiritsugu/moon.webp", import.meta.url).href,
  new URL("../../../assets/fate/kiritsugu/promise.webp", import.meta.url).href,
];

export default function KiritsuguHome(props: { cover: string; enabled: boolean }) {
  const urls = [untrack(() => props.cover), ...scenes];
  const initial = readKiritsuguPrefs();
  const initialEnabled = untrack(() => props.enabled);
  const initialBook = initial?.book ?? false;
  const initialTime = initial ? initial.time : initialEnabled ? 0 : 6.25;
  const initialWantPlay = initial ? initial.play : true;
  const initialFinished = isFinishedAt(initialTime);
  const [ready, setReady] = createSignal(false);
  const [canPlay, setCanPlay] = createSignal(false);
  const [issue, setIssue] = createSignal(false);
  const [play, setPlay] = createSignal(!initialBook && !initialFinished && initialWantPlay && initialEnabled);
  const [finished, setFinished] = createSignal(initialFinished);
  const [page, setPage] = createSignal(chapterAt(initialTime));
  const [book, setBook] = createSignal(initialBook);
  const [frame, setFrame] = createSignal(initial?.frame ?? -1);
  const [letters, setLetters] = createSignal(initial?.letters ?? true);
  const [rate, setRate] = createSignal(initial?.rate ?? 1);
  const bonus = () => page() === 6;
  const from = () => (bonus() ? starts[6] : 0);
  const duration = () => (bonus() ? starts[7] - starts[6] : starts[6]);
  const playLabel = () => (issue() ? "重试" : finished() ? "重新播放" : play() ? "暂停演出" : "继续播放");
  let player: ReturnType<typeof mountPlayer>;
  let canvas!: HTMLCanvasElement, seek!: HTMLInputElement, counter!: HTMLSpanElement;
  let currentTime = initialTime,
    currentBook = initialBook,
    currentFrame = initial?.frame ?? -1,
    currentLetters = initial?.letters ?? true,
    currentRate = initial?.rate ?? 1,
    wantPlay = initialWantPlay,
    hasPersisted = initial !== null,
    lastEnabled = initialEnabled,
    saved = initial?.saved ?? 0,
    resumeMain = initial?.resumeMain ?? false,
    resumeBook = initialBook,
    savedFrame = initial?.savedFrame ?? -1;
  function persist() {
    hasPersisted = true;
    writeKiritsuguPrefs({
      book: currentBook,
      play: wantPlay,
      time: player?.time ?? currentTime,
      frame: currentBook ? currentFrame : -1,
      letters: currentLetters,
      rate: currentRate,
      saved,
      resumeMain,
      savedFrame,
    });
  }
  function selectFrame(next: number, save = true) {
    currentFrame = next;
    setFrame(next);
    if (save) persist();
  }
  function report(t: number, ended: boolean) {
    currentTime = t;
    const prevLabel = counter.textContent;
    setPage(chapterAt(t));
    setReady(true);
    if (ended) {
      wantPlay = false;
      setPlay(false);
      setFinished(true);
    }
    const local = t >= starts[6] ? t - starts[6] : t;
    seek.valueAsNumber = local;
    const label = clock(ended ? Math.ceil(local) : local);
    if (prevLabel !== label) counter.textContent = label;
    if (ended || (t > 0 && prevLabel !== label)) persist();
  }
  // Pass the new values directly. Solid can batch signal writes until the event ends.
  function update(
    t = player?.time ?? currentTime,
    running = play(),
    {
      reading = currentBook,
      showText = currentLetters,
      speed = currentRate,
      save = true,
      keepPlayPref = false,
    } = {},
  ) {
    const done = isFinishedAt(t);
    const playing = running && !reading && !done && props.enabled;
    currentTime = t;
    currentBook = reading;
    if (!reading) currentFrame = -1;
    currentLetters = showText;
    currentRate = speed;
    if (!keepPlayPref) wantPlay = !reading && !done && running;
    setIssue(false);
    setBook(reading);
    if (!reading) setFrame(-1);
    setLetters(showText);
    setRate(speed);
    setPlay(playing);
    setFinished(done);
    setPage(chapterAt(t));
    player?.update(t, playing, reading, showText, speed);
    if (save) persist();
  }
  function toggle() {
    if (!props.enabled) return;
    update(finished() ? from() : player?.time ?? currentTime, !play());
  }
  function goTo(i: number) {
    selectFrame(-1, false);
    const at = i === 0 ? 0 : starts[i] + wipes[i] + 0.001;
    update(props.enabled || currentBook ? at : starts[i] + (starts[i + 1] - starts[i]) * 0.84, props.enabled);
  }
  function moon() {
    if (!bonus()) {
      saved = player?.time ?? currentTime;
      resumeMain = currentBook ? resumeBook : play();
      savedFrame = currentFrame;
      selectFrame(-1, false);
      update(starts[6] + (props.enabled || currentBook ? 0 : 2.95), true);
    } else {
      selectFrame(currentBook ? savedFrame : -1, false);
      resumeBook = resumeMain;
      update(saved, resumeMain);
    }
  }
  function reader() {
    selectFrame(-1, false);
    if (currentBook) {
      const restart = finished();
      const baseTime = restart ? from() : player?.time ?? currentTime;
      const targetTime = !props.enabled && baseTime === 0 ? 6.25 : baseTime;
      update(targetTime, restart ? true : resumeBook, { reading: false });
    } else {
      resumeBook = play();
      update(undefined, false, { reading: true });
    }
  }
  function step(dir: number) {
    const here = page(),
      next = currentFrame + dir;
    if (next < 0 && here === 0) return;
    if (next < 0 && bonus()) {
      moon();
      return;
    }
    if (next >= (bonus() ? 3 : 4)) {
      if (here === 5) {
        moon();
        selectFrame(0);
        return;
      }
      goTo(bonus() ? 0 : here + 1);
      selectFrame(0);
      return;
    }
    if (next < 0) {
      goTo(here - 1);
      selectFrame(3);
      return;
    }
    selectFrame(next);
  }
  onSettled(() => {
    player = mountPlayer(canvas, urls, report, () => {
      setIssue(true);
      setPlay(false);
    });
    setCanPlay(Boolean(player));
    if (player) {
      const enabled = untrack(() => props.enabled);
      const startAt = !enabled && !currentBook && currentTime === 0 ? 6.25 : currentTime;
      untrack(() =>
        update(startAt, wantPlay, {
          reading: currentBook,
          showText: currentLetters,
          speed: currentRate,
          save: false,
          keepPlayPref: !enabled,
        }),
      );
    } else {
      setBook(true);
    }
    const flushPrefs = () => {
      if (hasPersisted || currentBook || !wantPlay || (player && player.time > 0)) persist();
    };
    const onVisibility = () => {
      if (document.hidden) flushPrefs();
    };
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("pagehide", flushPrefs);
    return () => {
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("pagehide", flushPrefs);
      flushPrefs();
      player?.dispose();
      player = undefined;
    };
  });
  createEffect(
    () => props.enabled,
    (enabled) => {
      if (enabled === lastEnabled) return;
      lastEnabled = enabled;
      if (!player) return;
      untrack(() =>
        update(enabled && finished() ? from() : player?.time ?? currentTime, enabled, {
          keepPlayPref: !enabled,
        }),
      );
    },
  );
  return (
    <section
      class={[
        "kiri",
        { "kiri-ready": ready() || book(), "kiri-night": bonus(), "kiri-book": book(), "kiri-clean": !letters() },
      ]}
      aria-label="卫宫切嗣 · 动态分镜"
    >
      <div class="kiri-stage">
        <button
          type="button"
          class="kiri-film"
          onClick={toggle}
          disabled={!props.enabled || book()}
          aria-label={playLabel()}
        >
          <canvas ref={canvas} aria-label={names[page()]} />
        </button>
        <Show when={book()}>
          <Loading>
            <Reader
              urls={urls}
              page={page()}
              frame={frame()}
              select={(i) => (currentFrame === -1 ? selectFrame(i) : step(1))}
            />
          </Loading>
        </Show>
      </div>
      <aside class="kiri-index" aria-label="分镜目录">
        <div class="kiri-title">
          <strong>{bonus() ? names[6] : "卫宫切嗣"}</strong>
          <span>{bonus() ? subtitles[6] : "EMIYA KIRITSUGU"}</span>
        </div>
        <div class="kiri-acts">
          <For each={names.slice(0, 6)}>
            {(name, i) => (
              <button
                type="button"
                title={name}
                aria-label={name}
                aria-pressed={page() === i() ? "true" : "false"}
                onClick={() => goTo(i())}
              >
                <b>0{i() + 1}</b>
                <span>
                  {name}
                  <small>{subtitles[i()]}</small>
                </span>
              </button>
            )}
          </For>
        </div>
      </aside>
      <div class="kiri-bar">
        <div class="kiri-main" hidden={book()}>
          <button
            type="button"
            class="kiri-play"
            aria-label={playLabel()}
            title={props.enabled ? playLabel() : "特效已关闭"}
            disabled={!props.enabled}
            onClick={toggle}
          >
            <svg viewBox="0 0 24 24">
              <path fill="currentColor" stroke="none" d={play() ? "M5 3h5v18H5zm9 0h5v18h-5z" : "M5 2L22 12 5 22Z"} />
            </svg>
          </button>
          <span class="kiri-clock">
            <span ref={counter}>0:00</span> / {clock(Math.ceil(duration()))}
          </span>
          <input
            class="kiri-seek"
            type="range"
            aria-label="分镜进度"
            ref={seek}
            min="0"
            max={duration()}
            step=".01"
            onInput={(e) => update(from() + Math.min(duration() - 0.001, e.currentTarget.valueAsNumber))}
          />
          <button
            type="button"
            title="调整播放速度"
            disabled={!props.enabled}
            onClick={() => update(undefined, undefined, { speed: rates[(rates.indexOf(currentRate) + 1) % rates.length] })}
          >
            {rate()}×
          </button>
          <button type="button" title="从头播放" disabled={!props.enabled} onClick={() => update(from(), true)}>
            <svg viewBox="0 0 24 24">
              <path d="M4 9a8.4 8.4 0 1 1 .8 8M4 3v6h6" />
            </svg>
          </button>
        </div>
        <Show when={book() && frame() < 0}>
          <span class="kiri-chapter">
            {bonus() ? "EX" : "0" + (page() + 1)}　{names[page()]}
          </span>
        </Show>
        <Show when={frame() >= 0}>
          <div class="kiri-steps">
            <button type="button" disabled={!page() && !frame()} onClick={() => step(-1)}>
              ← 上一格
            </button>
            <button type="button" onClick={() => selectFrame(-1)}>
              整页阅读
            </button>
            <button type="button" onClick={() => step(1)}>
              下一格 →
            </button>
          </div>
        </Show>
        <div class="kiri-tools">
          <button
            type="button"
            title={letters() ? "隐藏文字" : "显示文字"}
            aria-pressed={letters() ? "true" : "false"}
            onClick={() => update(undefined, undefined, { showText: !currentLetters })}
          >
            <svg viewBox="0 0 24 24">
              <path d="M1 12Q12 -3 23 12Q12 27 1 12Z" />
              <circle cx="12" cy="12" r="3.7" />
            </svg>
          </button>
          <button type="button" title={bonus() ? "返回正文" : "月下的约定"} onClick={moon}>
            <svg viewBox="0 0 24 24">
              <path
                d={
                  bonus() ? "M4 4l16 16M20 4L4 20" : "M20.8 14A9 9 0 1 1 10 3.1 7.6 7.6 0 0 0 20.8 14ZM18 1v6M15 4h6"
                }
              />
            </svg>
          </button>
          <button type="button" class="kiri-reader" disabled={book() && !canPlay()} onClick={reader}>
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <path d={book() ? "M5 3L20 12 5 21Z" : "M2 4h20v16H2zM13 4l-3 16M12 12h10"} />
            </svg>
            {book() ? "播放分镜" : "阅读漫画"}
          </button>
        </div>
      </div>
    </section>
  );
}
