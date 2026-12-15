import { createEffect, createMemo, createSignal, For, Show, untrack } from "solid-js";
import { rememberModelPick } from "../../modelRecency";
import { modelChoices, resolveAvailableModel, sceneModel, state } from "../../store";
import { modelOptionsOf } from "../ConfigSelects";
import title from "../../assets/shinjuku/title.webp";
import { mountDuo, type Phase } from "./playback";
import { teamFor, teams, type Team } from "./teams";
import { Signature } from "./Signature";
import "./stage.css";

const preference = "fd:shinjuku:autoplay";
const [automatic, setAutomatic] = createSignal(localStorage.getItem(preference) !== "off");

interface Props {
  agentKind: string;
  model: string;
  peer?: string | null;
  automatic?: boolean;
  onPick?: (model: string) => void;
  disabled?: boolean;
  thread?: string;
  focused?: boolean;
  running?: boolean;
}

export default function Shinjuku(props: Props) {
  const chat = untrack(() => props.thread !== undefined);
  const target = createMemo(() => {
    if (!chat && state.settings?.simpleMode) {
      return { agentKind: "lyra", model: state.modelOptions.lyra?.serverSceneModels?.lightweight ?? "" };
    }
    if (!chat && props.automatic) {
      try {
        return sceneModel("lightweight");
      } catch {
        return { agentKind: "", model: "" };
      } // 场景尚未配置
    }
    return { agentKind: props.agentKind, model: props.model };
  });
  const source = () =>
    props.peer === undefined
      ? undefined
      : (props.peer && state.peerModels[props.peer]?.options[target().agentKind]) || null;
  const selected = createMemo(() => {
    const { agentKind, model } = target();
    const value = model || resolveAvailableModel(agentKind, "", source());
    const name = modelChoices(agentKind, source()).find((m) => m.value === value)?.name;
    return teamFor(value, name, agentKind);
  });
  const team = () => selected() ?? teams[0];

  // 只展示当前后端确实可选的家族。沿用选择器的版本/强度折叠和最近使用顺序。
  const picks = createMemo(() => {
    if (!props.onPick) return [];
    const { agentKind, model } = target();
    const options = modelOptionsOf(agentKind, false, source(), true, model);
    const byTeam = new Map<Team, (typeof options)[number]>();
    for (const option of options) {
      const group = teamFor(option.value, option.label);
      if (group && option.value && (!byTeam.has(group) || option.value === model)) byTeam.set(group, option);
    }
    return teams.filter((group) => byTeam.has(group)).map((group) => ({ group, option: byTeam.get(group)! }));
  });
  let base!: HTMLCanvasElement, overlay!: HTMLCanvasElement, bar!: HTMLSpanElement;
  let player: ReturnType<typeof mountDuo> | undefined;
  const scene = createMemo(() => ({ group: team(), thread: props.thread }));
  const [status, setStatus] = createSignal<{ scene: ReturnType<typeof scene>; phase: Phase }>();
  const phase = () => {
    const current = status();
    return current?.scene === scene() ? current.phase : "loading";
  };
  const playing = () => phase() === "playing";
  const [expanded, setExpanded] = createSignal<ReturnType<typeof scene>>();
  const focused = () => props.focused !== false;
  let previousThread: string | undefined;
  createEffect(scene, (current) => {
    const { group, thread } = current;
    // 进入会话直接显示双人待机，避免打开历史或从首页发送时重复演出。
    const autoplay = untrack(automatic) && (!chat || previousThread === thread);
    previousThread = thread;
    player = mountDuo(
      group,
      chat,
      base,
      overlay,
      bar,
      (phase) => {
        if (phase === "idle" || phase === "error") setExpanded(undefined);
        setStatus({ scene: current, phase });
      },
      autoplay,
      untrack(focused),
    );
    return () => player?.dispose();
  });
  createEffect(focused, (active) => player?.focus(active));
  createEffect(automatic, (enabled) => {
    if (!enabled) player?.skipAuto();
  });
  function toggleAuto() {
    const next = !automatic();
    setAutomatic(next);
    localStorage.setItem(preference, next ? "on" : "off");
  }
  function toggleBattle() {
    if (playing()) player?.finish();
    else if (phase() !== "loading") {
      if (chat) setExpanded(scene());
      void player?.play();
    }
  }
  const control = () => ({ loading: "载入中", idle: "重播", playing: "跳过", error: "重试" })[phase()];
  return (
    <section
      class="sj-stage"
      data-team={team().id}
      data-phase={phase()}
      data-expanded={String(expanded() === scene() && playing())}
      data-running={String(!!props.running)}
      data-focused={String(focused())}
      aria-label="算力回战 · 新宿决战"
    >
      <div class="sj-duo">
        <Show when={!chat}>
          <div class="sj-logo">
            <img src={title} alt="算力回战" draggable={false} />
            <span>新宿决战</span>
          </div>
        </Show>
        <Show keyed when={team()}>
          {(group) => (
            <div class="sj-credit" data-number={"0" + (teams.indexOf(group) + 1)}>
              <div class="sj-place">
                第{group.act}幕　{group.place}
              </div>
              <h2>{group.skill}</h2>
              <div class="sj-pair">
                {group.partner}
                <i>×</i>
                {group.hero}
              </div>
              <div class="sj-quote">{playing() ? group.cue : group.quote}</div>
            </div>
          )}
        </Show>
        <Show when={chat}>
          <Signature id={team().id} />
        </Show>
        <div class="sj-controls">
          <button
            type="button"
            class="sj-play"
            onClick={toggleBattle}
            disabled={phase() === "loading"}
            title={(chat && !playing() ? "放大" : "") + control() + " · " + team().scene}
          >
            <svg
              width="15"
              height="15"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              stroke-width="2"
              aria-hidden="true"
            >
              <path d={playing() ? "M5 4v16l12-8z M20 4v16" : "M3 4v6h6 M4 10a8.5 8.5 0 1 1 2 8"} />
            </svg>
            {control()}
          </button>
          <button
            type="button"
            class="sj-auto"
            role="switch"
            aria-checked={automatic() ? "true" : "false"}
            onClick={toggleAuto}
            title="切换模型时自动演出"
            aria-label="自动演出"
          >
            <span aria-hidden="true" />
            <small>自动演出</small>
          </button>
        </div>
        <button
          class="sj-picture"
          type="button"
          onClick={toggleBattle}
          disabled={phase() === "loading"}
          aria-label={team().partner + "与" + team().hero + " · " + control() + team().scene}
        >
          <canvas ref={base} aria-hidden="true" />
          <canvas ref={overlay} aria-hidden="true" />
          <span class="sj-progress" ref={bar} />
        </button>
      </div>
      <Show when={picks().length > 1}>
        <div class="sj-picks" role="group" aria-label="快速切换模型">
          <For each={picks()}>
            {({ group, option }) => (
              <button
                type="button"
                title={option.label}
                disabled={props.disabled}
                aria-pressed={group === selected() ? "true" : "false"}
                style={{ "--sj-tab": group.tone }}
                onClick={() => {
                  if (group === selected()) return;
                  rememberModelPick(props.agentKind, option.value);
                  props.onPick?.(option.value);
                }}
              >
                <i>{"0" + (teams.indexOf(group) + 1)}</i>
                <span>
                  {group.model}
                  <small>{group.hero}</small>
                </span>
              </button>
            )}
          </For>
        </div>
      </Show>
    </section>
  );
}
