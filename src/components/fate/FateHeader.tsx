import { createEffect, createMemo } from "solid-js";
import { createThreadViewAccessor, state } from "../../store";
import { chapters, paintings, bylines, faces } from "./chapters";
import { animate, useMode, nextMode, labels } from "./motion";
import { drawHeader } from "./banner";
import "./chat.css";

export default function FateHeader(props: { threadId?: string; title?: string } = {}) {
  const mode = useMode();
  const red = () => state.theme === "fate-archer";
  const tid = () => props.threadId ?? state.currentId ?? "";
  const view = createThreadViewAccessor(tid);
  // Saber 顶部立绘/章节跟随当前 state.fateChapter：切换会话或分屏不跳变，仅回到新会话页时重新抽取。
  const index = createMemo(() => (red() ? 5 : (state.fateChapter ?? 0)));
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
    () => [index(), mode()] as const,
    ([chapter, setting]) => {
      const scope = canvas.closest<HTMLElement>(".chat-primary")!;
      scope.style.setProperty("--fate-face", "url(" + paintings[chapter] + ")");
      scope.style.setProperty("--fate-pos", faces[chapter] ?? "75% 0%");
      const animation = animate(canvas, true, setting, async (ctx) => ({
        paint(t, w, h) {
          drawHeader(ctx, w, h, chapter === 5 ? 1 : 0, chapter, t, animation.progress());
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
        "background-image": "url(" + paintings[index()] + ")",
        "background-position": "70% " + (bylines[index()] ?? 6) + "%",
      }}
    >
      <canvas ref={canvas} aria-hidden="true" />
      <div>
        <small>{red() ? "Archer  ⁄  无限剑制" : "Saber  ⁄  " + chapters[index()]?.name}</small>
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
