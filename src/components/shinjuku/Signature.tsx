import { Match, Switch } from "solid-js";
import type { Team } from "./teams";

/** 会话中沿用每组的术式图形，响应生成时加快节奏。所有动画只作用于图形内部。 */
export function Signature(props: { id: Team["id"] }) {
  return (
    <svg
      class="sj-mark"
      aria-hidden="true"
      viewBox="0 0 180 64"
      fill="none"
      stroke="currentColor"
      stroke-width="1.25"
    >
      <Switch>
        <Match when={props.id === "deepseek"}>
          <path d="M1 40 Q22 21 48 40 T95 40 T142 40 T189 40 M-8 48 Q18 31 42 48 T90 48 T138 48 T186 48" />
          <path
            class="sj-tide"
            fill="currentColor"
            d="M75 5 Q92 6 99 18 Q110 8 129 13 Q116 23 102 23 Q92 40 54 37 Q83 32 93 21 Q80 17 75 5Z"
          />
        </Match>
        <Match when={props.id === "claude"}>
          <g class="sj-seal">
            <circle cx="90" cy="32" r="28" stroke-dasharray="1 4" stroke-width="4" />
            <circle cx="90" cy="32" r="24" />
            <path d="M90 8 L107 49 L66 32 L107 15 L90 56 L73 15 L114 32 L73 49 Z" />
          </g>
          <path d="M10 32H55 M125 32H170 M31 32l4 -4 4 4 -4 4z M141 32l4 -4 4 4 -4 4z" />
        </Match>
        <Match when={props.id === "gpt"}>
          <path d="M42 41Q62 2 90 23T140 20 M42 50Q62 11 90 32T140 29" />
          <path class="sj-bolt" d="M3 51 L53 31 L41 49 L104 11 L86 39 L134 15 L125 30 L176 8" stroke-width="3" />
        </Match>
        <Match when={props.id === "qwen"}>
          <path d="M10 50 Q68 40 80 50 T162 49 M39 56H137" />
          <path
            class="sj-crane"
            d="M48 31L77 33L90 7L94 30L128 14L105 38L127 22L143 26L128 27L103 43L76 36Z M79 34L105 38L94 30L86 39Z"
          />
        </Match>
        <Match when={props.id === "minimax"}>
          <g transform="rotate(-8 90 32)">
            <path d="M18 14H162 M18 50H162 M60 20V44 M120 20V44" />
            <path class="sj-film" d="M18 20H162 M18 44H162" stroke-width="4" stroke-dasharray="6 6" />
            <path d="M85 25L97 32L85 39Z" fill="currentColor" />
          </g>
        </Match>
        <Match when={props.id === "gemini"}>
          <ellipse cx="90" cy="32" rx="61" ry="17" transform="rotate(-17 90 32)" />
          <ellipse cx="90" cy="32" rx="61" ry="17" transform="rotate(17 90 32)" stroke="#ffbafe" />
          <g class="sj-stars" fill="currentColor" stroke="none">
            <path d="M52 4Q54 18 67 20Q54 22 52 36Q50 22 37 20Q50 18 52 4Z" />
            <path d="M128 28Q130 42 143 44Q130 46 128 60Q126 46 113 44Q126 42 128 28Z" fill="#ffbafe" />
          </g>
        </Match>
      </Switch>
    </svg>
  );
}
