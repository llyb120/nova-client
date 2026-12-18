import { createSignal, createUniqueId, onSettled, Show } from "solid-js";
import { layout } from "./pages";

export default function Reader(props: {
  urls: string[];
  page: number;
  frame: number;
  select: (frame: number) => void;
}) {
  const prefix = "kiri-" + createUniqueId();
  let svg!: SVGSVGElement;
  const [portrait, setPortrait] = createSignal(false);
  onSettled(() => {
    const observer = new ResizeObserver(([e]) => setPortrait(e.contentRect.width < e.contentRect.height * 1.2));
    observer.observe(svg);
    return () => observer.disconnect();
  });
  function select(e: MouseEvent | KeyboardEvent) {
    const target = (e.target as Element).closest("[data-frame]");
    if (target) {
      e.preventDefault();
      props.select(Number(target.getAttribute("data-frame")));
    }
  }
  return (
    <svg
      ref={svg}
      class="kiri-page"
      role="group"
      aria-label="漫画分镜"
      viewBox={portrait() ? "0 0 800 1320" : "0 0 1600 800"}
      onClick={select}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") select(e);
      }}
    >
      <defs>
        <Show
          when={props.page === 6}
          fallback={
            <image id={prefix + "-i" + (props.page + 1)} width="1536" height="1024" href={props.urls[props.page]} />
          }
        >
          <image id={prefix + "-i7"} width="1672" height="941" href={props.urls[6]} />
          <image id={prefix + "-i8"} width="1254" height="1254" href={props.urls[7]} />
        </Show>
      </defs>
      <g innerHTML={layout(props.page, props.frame, portrait(), prefix)} />
    </svg>
  );
}
