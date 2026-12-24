import type { JSX } from "@solidjs/web";
import type { TerminalMenuMode, ThreadMeta } from "../types";
import { threadCliKind } from "../utils";

type P = { size?: number; class?: string };

function svg(d: JSX.Element, p: P, viewBox = "0 0 24 24") {
  return (
    <svg
      width={p.size ?? 16}
      height={p.size ?? 16}
      viewBox={viewBox}
      fill="none"
      stroke="currentColor"
      stroke-width="2"
      stroke-linecap="round"
      stroke-linejoin="round"
      class={p.class}
    >
      {d}
    </svg>
  );
}

export const IconPlus = (p: P) => svg(<path d="M12 5v14M5 12h14" />, p);
export const IconMenu = (p: P) => svg(<path d="M4 7h16M4 12h16M4 17h16" />, p);
export const IconFolder = (p: P) =>
  svg(<path d="M4 20h16a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13c0 1.1.9 2 2 2Z" />, p);
export const IconGear = (p: P) =>
  svg(
    <>
      <path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z" />
      <circle cx="12" cy="12" r="3" />
    </>,
    p,
  );
export const IconStop = (p: P) => svg(<rect x="6" y="6" width="12" height="12" rx="2" fill="currentColor" stroke="none" />, p);
export const IconStopwatch = (p: P) =>
  svg(<><circle cx="12" cy="13" r="8" /><path d="M12 9v4l2.5 1.5M9 2h6M12 2v3M18 6l1.5-1.5" /></>, p);
export const IconSend = (p: P) => svg(<path d="m5 12 7-9 7 9M12 3v18" />, p);
export const IconTrash = (p: P) =>
  svg(<><path d="M3 6h18" /><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6" /><path d="M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2" /></>, p);
export const IconChevron = (p: P & { open?: boolean }) =>
  svg(<path d={p.open ? "m6 9 6 6 6-6" : "m9 6 6 6-6 6"} />, p);
export const IconChevronLeft = (p: P) => svg(<path d="m15 6-6 6 6 6" />, p);
export const IconChevronRight = (p: P) => svg(<path d="m9 6 6 6-6 6" />, p);
export const IconCalendar = (p: P) =>
  svg(<><rect x="3" y="4" width="18" height="18" rx="2" /><path d="M16 2v4M8 2v4M3 10h18" /></>, p);
export const IconChat = (p: P) =>
  svg(<path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />, p);
export const IconPlay = (p: P) => svg(<polygon points="6 4 20 12 6 20 6 4" />, p);
export const IconPause = (p: P) =>
  svg(<><rect x="6" y="4" width="4" height="16" rx="1" /><rect x="14" y="4" width="4" height="16" rx="1" /></>, p);
export const IconRepeat = (p: P) =>
  svg(<><path d="m17 2 4 4-4 4" /><path d="M3 11v-1a4 4 0 0 1 4-4h14" /><path d="m7 22-4-4 4-4" /><path d="M21 13v1a4 4 0 0 1-4 4H3" /></>, p);
export const IconTerminal = (p: P) => svg(<><path d="m4 17 6-6-6-6" /><path d="M12 19h8" /></>, p);
export const IconFile = (p: P) =>
  svg(<><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z" /><path d="M14 2v4a2 2 0 0 0 2 2h4" /></>, p);
export const IconPanelRight = (p: P) =>
  svg(<><rect x="3" y="4" width="18" height="16" rx="2" /><path d="M15 4v16" /></>, p);
export const IconPencil = (p: P) =>
  svg(<><path d="M21.17 6.83a2.83 2.83 0 0 0-4-4L3 17v4h4Z" /><path d="m15 5 4 4" /></>, p);
export const IconRefresh = (p: P) =>
  svg(<><path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8" /><path d="M21 3v5h-5" /><path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16" /><path d="M8 16H3v5" /></>, p);
export const IconSearch = (p: P) => svg(<><circle cx="11" cy="11" r="8" /><path d="m21 21-4.3-4.3" /></>, p);
export const IconBrowser = (p: P) =>
  svg(<><rect x="3" y="4" width="18" height="16" rx="2" /><path d="M3 9h18M6 6.5h.01M9 6.5h.01" /></>, p);
export const IconGlobe = (p: P) =>
  svg(<><circle cx="12" cy="12" r="10" /><path d="M12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20M2 12h20" /></>, p);
export const IconBrain = (p: P) =>
  svg(<><path d="M12 5a3 3 0 1 0-5.997.125 4 4 0 0 0-2.526 5.77 4 4 0 0 0 .556 6.588A4 4 0 1 0 12 18Z" /><path d="M12 5a3 3 0 1 1 5.997.125 4 4 0 0 1 2.526 5.77 4 4 0 0 1-.556 6.588A4 4 0 1 1 12 18Z" /></>, p);
export const IconWrench = (p: P) =>
  svg(<path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z" />, p);
export const IconMove = (p: P) =>
  svg(<><path d="M5 9l-3 3 3 3M9 5l3-3 3 3M15 19l-3 3-3-3M19 9l3 3-3 3M2 12h20M12 2v20" /></>, p);
export const IconCheck = (p: P) => svg(<path d="M20 6 9 17l-5-5" />, p);
export const IconPin = (p: P & { filled?: boolean }) =>
  svg(
    <path
      d="M12 17v5M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z"
      fill={p.filled ? "currentColor" : "none"}
    />,
    p,
  );
export const IconActivity = (p: P) =>
  svg(<path d="M22 12h-2.48a2 2 0 0 0-1.93 1.46l-2.35 8.36a.25.25 0 0 1-.48 0L9.24 2.18a.25.25 0 0 0-.48 0l-2.35 8.36A2 2 0 0 1 4.49 12H2" />, p);
export const IconLayers = (p: P) =>
  svg(
    <>
      <path d="m12.83 2.18a2 2 0 0 0-1.66 0L2.6 6.08a1 1 0 0 0 0 1.83l8.58 3.91a2 2 0 0 0 1.66 0l8.58-3.9a1 1 0 0 0 0-1.83Z" />
      <path d="m22 17.65-9.17 4.16a2 2 0 0 1-1.66 0L2 17.65" />
      <path d="m22 12.65-9.17 4.16a2 2 0 0 1-1.66 0L2 12.65" />
    </>,
    p,
  );
export const IconGitBranch = (p: P) =>
  svg(
    <>
      <line x1="6" y1="3" x2="6" y2="15" />
      <circle cx="18" cy="6" r="3" />
      <circle cx="6" cy="18" r="3" />
      <path d="M18 9a9 9 0 0 1-9 9" />
    </>,
    p,
  );
export const IconAlertCircle = (p: P) =>
  svg(
    <>
      <circle cx="12" cy="12" r="10" />
      <line x1="12" y1="8" x2="12" y2="12" />
      <line x1="12" y1="16" x2="12.01" y2="16" />
    </>,
    p,
  );
export const IconClock = (p: P) =>
  svg(
    <>
      <circle cx="12" cy="12" r="10" />
      <polyline points="12 6 12 12 16 14" />
    </>,
    p,
  );
export const IconMoreHorizontal = (p: P) =>
  svg(
    <>
      <circle cx="12" cy="12" r="1.4" fill="currentColor" stroke="none" />
      <circle cx="5" cy="12" r="1.4" fill="currentColor" stroke="none" />
      <circle cx="19" cy="12" r="1.4" fill="currentColor" stroke="none" />
    </>,
    p,
  );
export const IconCodexCli = (p: P) =>
  svg(
    <>
      <path d="M8 19H6a5 5 0 0 1-1-9.9 7 7 0 0 1 13.5 0A5 5 0 0 1 18 19h-2" />
      <path d="m9 11-3 3 3 3m6-6 3 3-3 3m-2-6-2 6" />
    </>,
    p,
  );
export const IconStar = (p: P & { filled?: boolean }) =>
  svg(
    <path
      d="m12 2.7 2.85 5.78 6.38.93-4.62 4.5 1.09 6.35L12 17.27l-5.7 3 1.09-6.35-4.62-4.5 6.38-.93L12 2.7Z"
      fill={p.filled ? "currentColor" : "none"}
    />,
    p,
  );
export const IconThumbUp = (p: P) =>
  svg(<><path d="M7 10v12H3V10h4Z" /><path d="M7 20h10.2a2 2 0 0 0 1.94-1.52l1.5-6A2 2 0 0 0 18.7 10H14l.7-4.2A3.25 3.25 0 0 0 11.5 2L7 10Z" /></>, p);
export const IconThumbDown = (p: P) =>
  svg(<><path d="M7 14V2H3v12h4Z" /><path d="M7 4h10.2a2 2 0 0 1 1.94 1.52l1.5 6A2 2 0 0 1 18.7 14H14l.7 4.2A3.25 3.25 0 0 1 11.5 22L7 14Z" /></>, p);
export const IconMerge = (p: P) =>
  svg(
    <>
      <circle cx="6" cy="6" r="2.5" />
      <circle cx="6" cy="18" r="2.5" />
      <circle cx="18" cy="12" r="2.5" />
      <path d="M6 8.5v7M8 7c3 1 5 3 7.5 4.4M8 17c3-1 5-3 7.5-4.4" />
    </>,
    p,
  );
export const IconClue = (p: P) =>
  svg(
    <>
      <circle cx="6" cy="6" r="2.5" />
      <circle cx="18" cy="12" r="2.5" />
      <circle cx="6" cy="18" r="2.5" />
      <path d="M8.5 6c4.2 0 4.5 4.4 7 5.5M8.5 18c4.2 0 4.5-4.4 7-5.5" />
    </>,
    p,
  );
export const IconOrchestrator = (p: P) =>
  svg(
    <>
      <rect x="2.5" y="4" width="6" height="6" rx="1.5" />
      <rect x="15.5" y="4" width="6" height="6" rx="1.5" />
      <rect x="9" y="14.5" width="6" height="6" rx="1.5" />
      <path d="M8.5 7h7M18.5 10v2a2 2 0 0 1-2 2H15M5.5 10v2a2 2 0 0 0 2 2H9" />
    </>,
    p,
  );
export const IconEye = (p: P) =>
  svg(<><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7-10-7-10-7Z" /><circle cx="12" cy="12" r="3" /></>, p);
export const IconCopy = (p: P) =>
  svg(<><rect x="9" y="9" width="13" height="13" rx="2" /><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" /></>, p);
export const IconUndo = (p: P) =>
  svg(<><path d="M3 7v6h6" /><path d="M21 17a9 9 0 0 0-9-9 9 9 0 0 0-6.7 3L3 13" /></>, p);
export const IconX = (p: P) => svg(<path d="M18 6 6 18M6 6l12 12" />, p);
export const IconShare = (p: P) =>
  svg(<><circle cx="18" cy="5" r="3" /><circle cx="6" cy="12" r="3" /><circle cx="18" cy="19" r="3" /><path d="m8.6 13.5 6.8 4M15.4 6.5l-6.8 4" /></>, p);
export const IconBell = (p: P) =>
  svg(<><path d="M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9" /><path d="M10.3 21a1.94 1.94 0 0 0 3.4 0" /></>, p);
export const IconDownload = (p: P) =>
  svg(<><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" /><path d="M7 10l5 5 5-5" /><path d="M12 15V3" /></>, p);
export const IconUpload = (p: P) =>
  svg(<><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" /><path d="m17 8-5-5-5 5" /><path d="M12 3v12" /></>, p);
export const IconPaperclip = (p: P) =>
  svg(<path d="M21.44 11.05l-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.48" />, p);
export const IconBroadcast = (p: P) =>
  svg(<><circle cx="12" cy="12" r="2" /><path d="M16.24 7.76a6 6 0 0 1 0 8.49M7.76 16.24a6 6 0 0 1 0-8.49M19.07 4.93a10 10 0 0 1 0 14.14M4.93 19.07a10 10 0 0 1 0-14.14" /></>, p);
// 首页沿用应用图标（指向 public/app-icon.png 28.9KB，避免 Vite 打包根目录 3MB 原图）；标题栏使用独立矢量标记。
export const IconLogo = (p: P) =>
  svg(
    <image href="./app-icon.png" width="24" height="24" />,
    p,
  );
export const IconNovaMark = (p: P) =>
  svg(
    <>
      <path d="M5 18V6l14 12V6" />
      <path d="M18.5 2v4M16.5 4h4" />
    </>,
    p,
  );
export const IconAntigravity = (p: P) => svg(<path d="M3 18c5 0 6-12 9-12s4 12 9 12M8 16c2-2 6-2 8 0" />, p);
export const IconAntigravityCli = (p: P) =>
  svg(
    <>
      <path
        d="M12 3.2c2.8 0 4.5 9.8 8.6 13.8.5.5.1 1.4-.6 1.4h-2.8c-.5 0-1-.3-1.3-.8-1.6-2.5-2.6-6.2-3.9-8.8-1.3 2.6-2.3 6.3-3.9 8.8-.3.5-.8.8-1.3.8H4c-.7 0-1.1-.9-.6-1.4C7.5 13 9.2 3.2 12 3.2Z"
        fill="currentColor"
        stroke="none"
      />
      <path
        d="M7.6 18.6c2.6-2.1 6.2-2.1 8.8 0 .5.4.2 1.2-.4 1.2H8c-.6 0-.9-.8-.4-1.2Z"
        fill="currentColor"
        stroke="none"
        opacity="0.72"
      />
    </>,
    p,
  );
export const IconDevinCli = (p: P) =>
  svg(
    <>
      <path d="M4.5 3.5H9v17H4.5v-17Z" fill="currentColor" stroke="none" />
      <path
        d="M9 3.5h3a8.5 8.5 0 0 1 0 17H9v-3.8h3a4.7 4.7 0 0 0 0-9.4H9V3.5Z"
        fill="currentColor"
        stroke="none"
        opacity="0.72"
      />
      <circle cx="12.4" cy="12" r="2.2" fill="currentColor" stroke="none" />
    </>,
    p,
  );
export const IconLyra = (p: P) =>
  svg(
    <>
      <path d="M5 3h5v11l4 4H5V3Z" fill="currentColor" stroke="none" />
      <path d="m10 14 4 4h7l-3-4h-8Z" fill="currentColor" stroke="none" opacity="0.72" />
      <path d="m17 3 .9 2.1L20 6l-2.1.9L17 9l-.9-2.1L14 6l2.1-.9L17 3Z" fill="currentColor" stroke="none" />
    </>,
    p,
  );

export const IconTerminalKind = (p: P & { kind?: TerminalMenuMode | "codex" | null }) => (
  <>
    {p.kind === "antigravity" ? (
      <IconAntigravityCli size={p.size} class={p.class} />
    ) : p.kind === "devin" ? (
      <IconDevinCli size={p.size} class={p.class} />
    ) : p.kind === "codex" ? (
      <IconCodexCli size={p.size} class={p.class} />
    ) : (
      <IconTerminal size={p.size} class={p.class} />
    )}
  </>
);

/** 根据会话元数据统一解析图标：Lyra / 反重力 CLI / Devin CLI / Codex / 普通终端 / Antigravity ACP。 */
export function ThreadKindIcon(props: {
  thread: Pick<
    ThreadMeta,
    "agentKind" | "model" | "terminalThread" | "terminalConfig" | "agyConversationId" | "devinSessionId" | "codexSessionId"
  >;
  size?: number;
  class?: string;
}) {
  const size = () => props.size ?? 13;
  const isCodexHint = () => {
    const t = props.thread;
    if (t.terminalThread) {
      const cmd = t.terminalConfig?.initCommand?.toLowerCase() ?? "";
      return /\bcodex\b/.test(cmd);
    }
    const model = t.model?.toLowerCase() ?? "";
    return model.startsWith("local-codex/") || model.includes("/codex");
  };
  return (
    <>
      {props.thread.terminalThread ? (
        (() => {
          const cliKind = threadCliKind(props.thread);
          if (cliKind === "antigravity") return <IconAntigravityCli size={size()} class={props.class} />;
          if (cliKind === "devin") return <IconDevinCli size={size()} class={props.class} />;
          if (cliKind === "codex" || isCodexHint()) return <IconCodexCli size={size()} class={props.class} />;
          return <IconTerminal size={size()} class={props.class} />;
        })()
      ) : isCodexHint() ? (
        <IconCodexCli size={size()} class={props.class} />
      ) : props.thread.agentKind === "antigravity" ? (
        <IconAntigravity size={size()} class={props.class} />
      ) : (
        <IconLyra size={size()} class={props.class} />
      )}
    </>
  );
}
export const IconCompress = (p: P) =>
  svg(<path d="M8 3v3a2 2 0 0 1-2 2H3M21 8h-3a2 2 0 0 1-2-2V3M3 16h3a2 2 0 0 1 2 2v3M16 21v-3a2 2 0 0 1 2-2h3" />, p);
export const IconBlueprint = (p: P) =>
  svg(
    <>
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2v2.5M12 19.5V22M4.93 4.93l1.77 1.77M17.3 17.3l1.77 1.77M2 12h2.5M19.5 12H22M4.93 19.07l1.77-1.77M17.3 6.7l1.77-1.77" />
    </>,
    p,
  );
export const IconStarlight = (p: P) =>
  svg(
    <>
      <path d="M20.5 14.5A8.5 8.5 0 0 1 9.5 3.5a8.5 8.5 0 1 0 11 11Z" />
      <path d="M17.5 4v3M16 5.5h3" />
    </>,
    p,
  );
export const IconPrism = (p: P) =>
  svg(
    <>
      <path d="M12 4 4 19h16L12 4Z" />
      <path d="M12 4v15" opacity="0.45" />
      <path d="M16.5 10.5 21 8.5M18 14l3.5.5" />
    </>,
    p,
  );
export const IconRainbow = IconPrism;
export const IconOldSword = (p: P) =>
  svg(
    <>
      <circle cx="5.5" cy="18.5" r="2" />
      <path d="M7 17 19.5 4.5" />
      <path d="M8.5 11.5 12.5 15.5" />
      <path d="M16.5 4.5h3v3" />
    </>,
    p,
  );
export const IconSun = (p: P) =>
  svg(
    <>
      <circle cx="12" cy="12" r="4.6" />
      <path d="M12 1v3m0 16v3M1 12h3m16 0h3M4.4 4.4l2 2m11.2 11.2 2 2m0-15.2-2 2M6.4 17.6l-2 2" />
    </>,
    p,
  );
export const IconMoon = (p: P) =>
  svg(
    <>
      <path d="M10 3a9 9 0 1 0 11 11A9 9 0 0 1 10 3Z" />
      <path d="M17 1l1 3 3 1-3 1-1 3-1-3-3-1 3-1Z" fill="currentColor" stroke="none" />
    </>,
    p,
  );
export const IconNanyuanMoon = (p: P) =>
  svg(
    <>
      <path d="M19.5 14.5A7.5 7.5 0 0 1 9.5 4.5a7.5 7.5 0 1 0 10 10Z" />
      <path d="M16.5 6.5c1.6-1.2 3.2-1.2 3.5.4-.1 1.6-1.7 2.4-3.5 1.8-.3-.8-.3-1.5 0-2.2Z" />
    </>,
    p,
  );
export const IconTwinSwords = (p: P) =>
  svg(
    <>
      <path d="M5 19 19 5M15 5h4v4M7.5 13.5 10.5 16.5" />
      <path d="M19 19 5 5M5 9V5h4M13.5 16.5 16.5 13.5" opacity="0.82" />
    </>,
    p,
  );
export const IconNyankoCat = (p: P) =>
  svg(
    <>
      <path d="M5.5 10.5 4.8 5.2l4.4 2.5a7.5 7.5 0 0 1 5.6 0l4.4-2.5-.7 5.3A6.8 6.8 0 0 1 12 19.2a6.8 6.8 0 0 1-6.5-8.7Z" />
      <path d="M8.8 12.6c.5-.6 1.3-.6 1.8 0M13.4 12.6c.5-.6 1.3-.6 1.8 0" />
      <path d="M10.7 15.1c.6.6 1.3.6 1.3 0 .0.6.7.6 1.3 0" />
    </>,
    p,
  );
export const IconKidHat = (p: P) =>
  svg(
    <>
      <path d="M7.2 13.5 8 5.4c.1-.7.7-1.2 1.4-1.2h5.2c.7 0 1.3.5 1.4 1.2l.8 8.1" />
      <path d="M4.2 13.8c2.4.9 13.2.9 15.6 0" />
      <path d="M7.6 11.2h8.8" opacity="0.72" />
      <circle cx="15" cy="17.2" r="2.1" />
      <path d="M13 17.6c-1.1.7-2 1.5-2.6 2.3" opacity="0.78" />
    </>,
    p,
  );
export const IconHaibaraSnow = (p: P) =>
  svg(
    <>
      <path d="M12 3.5v17M4.6 7.8l14.8 8.4M19.4 7.8 4.6 16.2" />
      <path d="M9.8 5.7 12 7.4l2.2-1.7M9.8 18.3 12 16.6l2.2 1.7" opacity="0.82" />
      <circle cx="12" cy="12" r="1.4" />
    </>,
    p,
  );
export const IconSplitRight = (p: P) =>
  svg(
    <>
      <rect x="3" y="4" width="18" height="16" rx="2" />
      <path d="M12 4v16" />
      <path d="M15.5 12h3M17 10.5v3" />
    </>,
    p,
  );

export function toolIcon(kind: string, size = 14) {
  switch (kind) {
    case "read":
      return <IconFile size={size} />;
    case "edit":
      return <IconPencil size={size} />;
    case "delete":
      return <IconTrash size={size} />;
    case "move":
      return <IconMove size={size} />;
    case "search":
      return <IconSearch size={size} />;
    case "execute":
      return <IconTerminal size={size} />;
    case "think":
      return <IconBrain size={size} />;
    case "fetch":
      return <IconGlobe size={size} />;
    default:
      return <IconWrench size={size} />;
  }
}
