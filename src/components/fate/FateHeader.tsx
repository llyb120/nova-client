import { createEffect, createMemo } from "solid-js";
import { createThreadViewAccessor, state } from "../../store";
import { fateScene, type FateScene } from "./chapters";
import { animate, useMode, nextMode, labels } from "./motion";
import { drawHeader } from "./banner";
import "./chat.css";

const portrait = (scene: FateScene) => "portrait" in scene ? scene.portrait : scene.art;

export default function FateHeader(props: { threadId?: string; title?: string }) {
  const mode = useMode();
  const tid = () => props.threadId ?? state.currentId ?? "";
  const view = createThreadViewAccessor(tid);
  // Saber 顶部立绘/章节跟随当前 state.fateChapter：切换会话或分屏不跳变，仅回到新会话页时重新抽取。
  const entry = createMemo(() => fateScene(state.theme, state.fateChapter));
  const displayTitle = createMemo(() => {
    const id = tid();
    return (
      props.title ||
      view.title() ||
      (id ? state.threads.find((t) => t.id === id)?.title : "") ||
      "新会话"
    );
  });
  let canvas!: HTMLCanvasElement;
  let burst: (() => void) | undefined;
  createEffect(
    () => [entry(), mode()] as const,
    ([scene, setting]) => {
      const scope = canvas.closest<HTMLElement>(".chat-primary")!;
      scope.style.setProperty("--fate-face", "url(" + portrait(scene) + ")");
      scope.style.setProperty("--fate-pos", scene.face);
      // The comic uses the first plate for the banner and avatar. Never run the
      // golden Servant particles (or the home film clock) behind a conversation.
      if (scene.key === "kiritsugu") {
        return () => {
          scope.style.removeProperty("--fate-face");
          scope.style.removeProperty("--fate-pos");
        };
      }
      const animation = animate(canvas, true, setting, async (ctx) => ({
        paint(t, w, h) {
          drawHeader(ctx, w, h, scene.key, t, animation.progress());
        },
      }));
      burst = animation.burst;
      burst();
      return () => {
        burst = undefined;
        animation.dispose();
        scope.style.removeProperty("--fate-face");
        scope.style.removeProperty("--fate-pos");
      };
    },
  );
  // Streamed tokens share an item ID. Only a new reply retriggers the ornament.
  createEffect(
    () => {
      const item = view.items().at(-1);
      return item?.type === "assistant" ? item.id : null;
    },
    (id) => {
      if (id !== null) burst?.();
    },
  );
  return (
    <div
      class="fate-banner"
      style={{
        "background-image": entry().key === "kiritsugu" ? undefined : "url(" + portrait(entry()) + ")",
        "background-position": ("portrait" in entry() ? "100% " : "70% ") + entry().byline + "%",
      }}
    >
      <canvas ref={canvas} aria-hidden="true" />
      <div>
        <small>{entry().role + "  ⁄  " + entry().name}</small>
        <strong>{displayTitle()}</strong>
      </div>
      <button
        type="button"
        class="fate-motion"
        aria-pressed={mode() === "on" ? "true" : "false"}
        title={mode() === "on" ? "关闭特效" : "开启特效"}
        onClick={nextMode}
      >
        ✧ {labels[mode()]}
      </button>
    </div>
  );
}
