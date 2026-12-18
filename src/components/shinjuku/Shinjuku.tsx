import { createEffect, createMemo, createSignal, Show, untrack } from "solid-js";
import { onStarlinkReconnected } from "../../starlink/bridge";
import { isWebStarlinkMode } from "../../starlink/env";
import { themeModule } from "../../themeAssets";
import { modelChoices, resolveAvailableModel, sceneModel, state } from "../../store";
import type { mountDuo, Phase } from "./playback";
import { teamFor, teams } from "./teams";
import { Signature } from "./Signature";
import "./stage.css";

const loadPlayback = themeModule("playback", () => import("./playback"));

interface Props {
  agentKind: string;
  model: string;
  peer?: string | null;
  automatic?: boolean;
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
    return teamFor(value, name, agentKind) ?? teams[0];
  });

  let base!: HTMLCanvasElement, overlay!: HTMLCanvasElement;
  let player: ReturnType<typeof mountDuo> | undefined;
  const [revision, retry] = createSignal(0);
  const scene = createMemo(() => ({ group: selected(), thread: props.thread, revision: revision() }));
  const [status, setStatus] = createSignal<{ scene: ReturnType<typeof scene>; phase: Phase }>();
  // 旧画面与标题一起保留，直至新模型的第一帧已经画好。
  const team = () => status()?.scene.group ?? scene().group;
  const phase = () => status()?.phase ?? "loading";
  if (isWebStarlinkMode()) createEffect(phase, current => {
    if (current === "error") return onStarlinkReconnected(() => retry(v => v + 1));
  });
  const playing = () => phase() === "playing";
  const focused = () => props.focused !== false;
  let previousThread: string | undefined;
  createEffect(scene, (current) => {
    const { group, thread } = current;
    // 进入会话直接显示双人待机，避免打开历史或从首页发送时重复演出。
    const enter = !chat || previousThread === thread;
    previousThread = thread;
    // 布局同步挂载。仅在主题启用时加载绘制代码和素材索引。
    let disposed = false;
    void loadPlayback().then(({ mountDuo }) => {
      if (disposed) return;
      player = mountDuo(
        group, chat, base, overlay,
        (phase) => setStatus({ scene: current, phase }),
        enter, untrack(focused),
      );
    }).catch((error) => {
      if (disposed) return;
      console.warn("算力回战加载失败", error);
      setStatus({ scene: current, phase: "error" });
    });
    return () => {
      disposed = true;
      player?.dispose();
      player = undefined;
    };
  });
  // 同宽的会话横幅也可能因角色切换而改变取景位置。
  createEffect(status, () => player?.layout());
  createEffect(focused, (active) => player?.focus(active));

  return (
    <section
      class="sj-stage"
      data-team={team().id}
      data-phase={phase()}
      data-running={String(!!props.running)}
      data-focused={String(focused())}
      aria-label="算力回战 · 新宿决战"
    >
      <div class="sj-picture" role="img" aria-label={team().partner + "与" + team().hero + " · " + team().scene}>
        <canvas ref={base} aria-hidden="true" />
        <canvas ref={overlay} aria-hidden="true" />
      </div>
      <div class="sj-caption">
        <Show when={!chat}>
          <div class="sj-brand">
            <i class="sj-logo" role="img" aria-label="算力回战" />
            <span>
              新宿
              <br />
              决战
            </span>
          </div>
        </Show>
        <Show keyed when={team()}>
          {(group) => (
            <div class="sj-credit">
              <div class="sj-place">
                <b>第{group.act}幕</b>
                <i aria-hidden="true" />
                {group.place}
              </div>
              <h2>{group.skill}</h2>
              <div class="sj-pair">
                {group.partner}
                <i>×</i>
                {group.hero}
              </div>
              <Show when={!chat}>
                <div class="sj-quote">{playing() ? group.cue : group.quote}</div>
              </Show>
            </div>
          )}
        </Show>
        <Show when={chat}>
          <Signature id={team().id} />
        </Show>
      </div>
    </section>
  );
}
