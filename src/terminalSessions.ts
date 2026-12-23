import { newBrowserUuid } from "./browserUuid";
import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Terminal, type ITheme } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { createSignal, untrack } from "solid-js";
import {
  AGY_SWARM_BOARD_SHORTCUT_BYTES,
  ALT_SCREEN_SCROLL_DOWN_BYTES,
  ALT_SCREEN_SCROLL_UP_BYTES,
  buildAgyAskKeySteps,
  buildAgyAskSkipSteps,
  buildDevinCancelSteps,
  classifyTerminalOutboundBytes,
  computeTerminalWriteGuardDelayMs,
  consumeAltScreenWheelDelta,
  encodeSoftMultilineTerminalChunks,
  findActivePendingAgyAsk,
  formatAgyPromptAfterImagePaste,
  isAgySlashUiCommand,
  isTerminalAutoReplyBytes,
  sanitizeTerminalPromptText,
  TERMINAL_CONTROL_REPLY_GUARD_MS,
  TERMINAL_ESC_GUARD_MS,
  type AgyAskSubmissionItem,
  type AltScreenWheelState,
  type TerminalKeyStep,
} from "./agyTerminalPrompt";
import { api } from "./ipc";
import { prepareTerminalPromptWithDelegateBrief, resetBriefSentRevision } from "./orchestrator";
import { promptDisplayOf, rememberPromptDisplay } from "./promptDisplay";
import { isThemePref, type ThemePref } from "./themes";
import { canStartHistoryTerminal, hostWindowTarget, isHostWindowThread } from "./starlink/windowTabs";
import {
  holdStarlinkResumeSync,
  isStarlinkActive,
  isStarlinkReloading,
  onStarlinkForegroundResumed,
  onStarlinkReconnected,
} from "./starlink/bridge";
import { isTauriRuntime, isWebStarlinkMode } from "./starlink/env";
import { clearTerminalCliPhase, isRunningTerminalCliPhase, setTerminalCliPhase } from "./terminalCliState";
import type { AgyTurn, TerminalCliKind } from "./types";

export type { TerminalCliKind };

export type TerminalEvent =
  | { type: "windowsPty"; build: number | null }
  | { type: "attached"; sessionId: string; viewerId: number; primary: boolean }
  | { type: "replay"; data: number[] }
  | { type: "role"; primary: boolean }
  | { type: "data"; data: number[] }
  | { type: "detached"; message: string }
  | { type: "exit"; code: number | null }
  | { type: "error"; message: string };
export type TerminalCreateInfo = {
  initCommand?: string;
  altScreen?: boolean;
  cliKind?: TerminalCliKind;
  sessionId?: string;
  viewerId?: number;
  reused?: boolean;
  primary?: boolean;
  cols?: number;
  rows?: number;
};
export type TerminalAttachInfo = {
  sessionId: string;
  viewerId: number;
  primary: boolean;
  altScreen: boolean;
  cliKind?: TerminalCliKind;
  cols: number;
  rows: number;
};
export type TerminalRuntimeSnapshotItem = {
  id: string;
  threadId?: string | null;
  cliKind?: TerminalCliKind | null;
  phase?: string | null;
  running: boolean;
  taskCount: number;
  subagentCount?: number;
  idleMs: number;
  hasChildProcess: boolean;
};
export type TerminalPromptSubmitMode = "none" | "enter" | "steer";
export type TerminalWritePromptOptions = {
  submit: TerminalPromptSubmitMode;
  useBracketedPaste?: boolean;
  allowEditorFastPath?: boolean;
};

/** Tests replace only this native IPC boundary, not xterm or the component. */
export const terminalApi = {
  create: (
    id: string,
    threadId: string | null,
    cwd: string,
    cols: number,
    rows: number,
    onEvent: Channel<TerminalEvent>,
    initCommand?: string | null,
    allowResume?: boolean,
  ) =>
    invoke<TerminalCreateInfo | void>("terminal_create", {
      id,
      threadId,
      cwd,
      cols,
      rows,
      onEvent,
      initCommand: initCommand ?? null,
      allowResume: !!allowResume,
    }),
  /** 接上目标机上已在运行的 PTY（不重新拉起 CLI）；后端回放最近历史输出。 */
  attach: (id: string, onEvent: Channel<TerminalEvent>, expectedThreadId?: string, cli?: TerminalCliKind | null) =>
    invoke<TerminalAttachInfo>("terminal_attach", {
      id, onEvent, expectedThreadId, expectedMode: cli === null ? "command" : cli,
    }),
  /** 只解除本视图订阅，保留对端进程。 */
  detach: (id: string, viewerId: number) => invoke<void>("terminal_detach", { id, viewerId }),
  /** 同尺寸重附着时一次性 nudge，让 TUI 立刻全屏重绘。 */
  redraw: (id: string) => invoke<void>("terminal_redraw", { id }),
  write: (id: string, data: number[]) => invoke<void>("terminal_write", { id, data }),
  writePrompt: (id: string, text: string, options: TerminalWritePromptOptions) =>
    invoke<void>("terminal_write_prompt", {
      id,
      text,
      submit: options.submit,
      useBracketedPaste: !!options.useBracketedPaste,
      allowEditorFastPath: options.allowEditorFastPath ?? true,
    }),
  resize: (id: string, cols: number, rows: number) => invoke<void>("terminal_resize", { id, cols, rows }),
  ack: (id: string, bytes: number, viewerId?: number | null) =>
    invoke<void>("terminal_ack", { id, bytes, viewerId: viewerId ?? null }),
  close: (id: string) => invoke<void>("terminal_close", { id }),
  snapshot: (checkShellChildren?: string[]) =>
    invoke<TerminalRuntimeSnapshotItem[]>("terminal_runtime_snapshot", {
      checkShellChildren: checkShellChildren ?? [],
    }),
};
const defaultTerminalWrite = terminalApi.write;
const defaultTerminalWritePrompt = terminalApi.writePrompt;
function terminalGroup() {
  let latestTabs: TerminalTab[] = [];
  const [tabs, setRawTabs] = createSignal<TerminalTab[]>([]);
  const [activeId, setActiveId] = createSignal("");
  const setTabs = (next: TerminalTab[] | ((prev: TerminalTab[]) => TerminalTab[])) => {
    latestTabs = typeof next === "function" ? next(latestTabs) : next;
    setRawTabs(latestTabs);
  };
  /** 同步读取当前最新标签列表，避免 Solid 2 信号合批尚未 flush 时同帧重复创建终端。 */
  const peekTabs = () => latestTabs;
  return { tabs, setTabs, peekTabs, activeId, setActiveId };
}
const terminalCancelListeners = new Set<(threadId: string) => void>();
export function onTerminalCancelSent(listener: (threadId: string) => void): () => void {
  terminalCancelListeners.add(listener);
  return () => {
    terminalCancelListeners.delete(listener);
  };
}
function notifyTerminalCancelSent(threadId: string | null | undefined) {
  if (!threadId) return;
  for (const listener of terminalCancelListeners) {
    try {
      listener(threadId);
    } catch {
      // ignore listener errors
    }
  }
}

export type TerminalGroup = ReturnType<typeof terminalGroup>;
const groups = new Map<string, TerminalGroup>();
export function getTerminalGroup(key: string): TerminalGroup {
  let group = groups.get(key);
  if (!group) { group = terminalGroup(); groups.set(key, group); }
  return group;
}
export type CreateTerminalTabOptions = {
  attachOnly?: boolean;
  confirmedStart?: boolean;
  expectedCli?: TerminalCliKind | null;
  initCommand?: string;
  fontSize?: number;
  allowResume?: boolean;
  altScreen?: boolean;
};

const clampFontSize = (n?: number) =>
  Math.min(24, Math.max(10, Math.round(n && Number.isFinite(n) ? n : 13)));

const TERMINAL_FONT_FAMILY =
  '"JetBrains Mono Variable", "Cascadia Mono", Consolas, "Microsoft YaHei UI", "PingFang SC", "Noto Sans Mono CJK SC", "Segoe UI Symbol", "Segoe UI Emoji", "Apple Color Emoji", monospace';

export type TerminalThemeMode = ThemePref;

const BASE_TERMINAL_THEMES = {
  "ink-dark": {
    background: "#141821",
    foreground: "#d6dce8",
    cursor: "#86a8ff",
    cursorAccent: "#141821",
    selectionBackground: "#2b3c5c",
    selectionInactiveBackground: "#222b3e",
    black: "#232938",
    red: "#e06c75",
    green: "#6cc895",
    yellow: "#deb968",
    blue: "#7aa6f7",
    magenta: "#b594ec",
    cyan: "#5cc2de",
    white: "#c7d0e0",
    brightBlack: "#6c778f",
    brightRed: "#eb868e",
    brightGreen: "#85d6a9",
    brightYellow: "#e8ca82",
    brightBlue: "#96baff",
    brightMagenta: "#c9aef5",
    brightCyan: "#7bd2ea",
    brightWhite: "#e6ebf5",
  },
  "ink-light": {
    background: "#eff3f9",
    foreground: "#242d3d",
    cursor: "#365fe0",
    cursorAccent: "#eff3f9",
    selectionBackground: "#cddcf7",
    selectionInactiveBackground: "#dce5f4",
    black: "#2a3345",
    red: "#c23d46",
    green: "#197a4f",
    yellow: "#966710",
    blue: "#2d58c8",
    magenta: "#6c4bb8",
    cyan: "#0d7a96",
    white: "#5d697e",
    brightBlack: "#6f7c91",
    brightRed: "#d44d56",
    brightGreen: "#208f5d",
    brightYellow: "#ad7916",
    brightBlue: "#3d6be0",
    brightMagenta: "#7f5ccf",
    brightCyan: "#148fae",
    brightWhite: "#3e4a5e",
  },
  rainbow: {
    background: "#f0f5fc",
    foreground: "#182235",
    cursor: "#4f6ef2",
    cursorAccent: "#f0f5fc",
    selectionBackground: "#d2defb",
    selectionInactiveBackground: "#e1e9f8",
    black: "#1e293b",
    red: "#cf3458",
    green: "#0c8260",
    yellow: "#8a6816",
    blue: "#3459e6",
    magenta: "#7346db",
    cyan: "#087b99",
    white: "#52627a",
    brightBlack: "#64748b",
    brightRed: "#e0486d",
    brightGreen: "#109872",
    brightYellow: "#9c771d",
    brightBlue: "#4f6ef2",
    brightMagenta: "#8a5cf6",
    brightCyan: "#0891b2",
    brightWhite: "#334155",
  },
  "gujian-dark": {
    background: "#151511",
    foreground: "#e8e0d2",
    cursor: "#d6ab6a",
    cursorAccent: "#151511",
    selectionBackground: "#3b3022",
    selectionInactiveBackground: "#2a231a",
    black: "#26221c",
    red: "#e3695d",
    green: "#72bc93",
    yellow: "#e2bc6e",
    blue: "#82aac9",
    magenta: "#be9bd4",
    cyan: "#7ab3a3",
    white: "#d6cbb9",
    brightBlack: "#857968",
    brightRed: "#ee857a",
    brightGreen: "#8cd0aa",
    brightYellow: "#eed08c",
    brightBlue: "#9bc0dc",
    brightMagenta: "#d2b4e5",
    brightCyan: "#96cabd",
    brightWhite: "#f2ebde",
  },
  "gujian-light": {
    background: "#f2ebdc",
    foreground: "#2a221a",
    cursor: "#9a682a",
    cursorAccent: "#f2ebdc",
    selectionBackground: "#e2d2b5",
    selectionInactiveBackground: "#ebe0cb",
    black: "#2e251c",
    red: "#b8382f",
    green: "#207650",
    yellow: "#966514",
    blue: "#2f5b85",
    magenta: "#744c94",
    cyan: "#246f68",
    white: "#665848",
    brightBlack: "#7b6d5c",
    brightRed: "#cb483e",
    brightGreen: "#288b60",
    brightYellow: "#ab761c",
    brightBlue: "#3b6c9c",
    brightMagenta: "#875caa",
    brightCyan: "#2c8279",
    brightWhite: "#44372a",
  },
  "nanyuan-dark": {
    background: "#12181c",
    foreground: "#e2eaee",
    cursor: "#8fb8c9",
    cursorAccent: "#12181c",
    selectionBackground: "#263a44",
    selectionInactiveBackground: "#1d2b33",
    black: "#1e272d",
    red: "#dc7278",
    green: "#72ba99",
    yellow: "#d9be8a",
    blue: "#8fb8c9",
    magenta: "#b89ece",
    cyan: "#78b4a8",
    white: "#cedae0",
    brightBlack: "#748690",
    brightRed: "#e98d93",
    brightGreen: "#8cd0b1",
    brightYellow: "#e8d2a4",
    brightBlue: "#aad0df",
    brightMagenta: "#ceb7e0",
    brightCyan: "#94ccc1",
    brightWhite: "#edf2f4",
  },
  "nanyuan-light": {
    background: "#f6f7f2",
    foreground: "#22262e",
    cursor: "#a64b5b",
    cursorAccent: "#f6f7f2",
    selectionBackground: "#ecd5da",
    selectionInactiveBackground: "#f2e5e8",
    black: "#262932",
    red: "#b5414e",
    green: "#277a5b",
    yellow: "#98712c",
    blue: "#3e698a",
    magenta: "#8c4a64",
    cyan: "#31736b",
    white: "#646b77",
    brightBlack: "#777e8a",
    brightRed: "#c7525f",
    brightGreen: "#2f8f6b",
    brightYellow: "#ab8034",
    brightBlue: "#4a7a9e",
    brightMagenta: "#a64b5b",
    brightCyan: "#3a877d",
    brightWhite: "#3d424d",
  },
  "zhaolie-dark": {
    background: "#101012",
    foreground: "#ece6df",
    cursor: "#df6146",
    cursorAccent: "#101012",
    selectionBackground: "#3b2320",
    selectionInactiveBackground: "#281a19",
    black: "#1b191d",
    red: "#eb6d5c",
    green: "#6db892",
    yellow: "#e8bc6e",
    blue: "#82aacb",
    magenta: "#c29cd2",
    cyan: "#72ada6",
    white: "#dcd4cb",
    brightBlack: "#827871",
    brightRed: "#f48878",
    brightGreen: "#88cfa9",
    brightYellow: "#f3cf88",
    brightBlue: "#9ec2de",
    brightMagenta: "#d6b5e4",
    brightCyan: "#8dc5be",
    brightWhite: "#f5f0ea",
  },
  "zhaolie-light": {
    background: "#f3f3ee",
    foreground: "#201f22",
    cursor: "#be4632",
    cursorAccent: "#f3f3ee",
    selectionBackground: "#f2d8cf",
    selectionInactiveBackground: "#f6e7e1",
    black: "#262428",
    red: "#bc4330",
    green: "#297353",
    yellow: "#9c6a1d",
    blue: "#366488",
    magenta: "#8c4a64",
    cyan: "#2b6862",
    white: "#646166",
    brightBlack: "#767277",
    brightRed: "#cf5440",
    brightGreen: "#338964",
    brightYellow: "#b47d24",
    brightBlue: "#45779e",
    brightMagenta: "#a35b78",
    brightCyan: "#367d76",
    brightWhite: "#3a383c",
  },
  "nyanko-light": {
    background: "#f6f2e6",
    foreground: "#27201a",
    cursor: "#d97732",
    cursorAccent: "#f6f2e6",
    selectionBackground: "#f2dec9",
    selectionInactiveBackground: "#f7eadc",
    black: "#2c241d",
    red: "#c8493c",
    green: "#3e7d4a",
    yellow: "#b36f22",
    blue: "#3b6e8c",
    magenta: "#9a5368",
    cyan: "#327a6e",
    white: "#6c5f52",
    brightBlack: "#857668",
    brightRed: "#dc5a4d",
    brightGreen: "#4d945a",
    brightYellow: "#cc812a",
    brightBlue: "#4a82a3",
    brightMagenta: "#b3647b",
    brightCyan: "#3d9183",
    brightWhite: "#42372d",
  },
  "nyanko-dark": {
    background: "#0d1615",
    foreground: "#e4f0eb",
    cursor: "#5cd6a6",
    cursorAccent: "#0d1615",
    selectionBackground: "#1d3a34",
    selectionInactiveBackground: "#162a26",
    black: "#14201e",
    red: "#e56357",
    green: "#5cd6a6",
    yellow: "#efc974",
    blue: "#6fb3cc",
    magenta: "#b896cf",
    cyan: "#72ddd0",
    white: "#cfe0da",
    brightBlack: "#6d887f",
    brightRed: "#f27d72",
    brightGreen: "#7ee5bc",
    brightYellow: "#f6da94",
    brightBlue: "#8ec8dd",
    brightMagenta: "#cdaee2",
    brightCyan: "#94ebe0",
    brightWhite: "#f0f8f5",
  },
  "kid-dark": {
    background: "#0b1127",
    foreground: "#f3f7ff",
    cursor: "#abdeff",
    cursorAccent: "#0b1127",
    selectionBackground: "#304770",
    selectionInactiveBackground: "#1b2747",
    black: "#151e3a",
    red: "#ff8299",
    green: "#73d8be",
    yellow: "#f4d492",
    blue: "#97baff",
    magenta: "#bfafff",
    cyan: "#79cfea",
    white: "#d0def8",
    brightBlack: "#8a9dc4",
    brightRed: "#ff9faf",
    brightGreen: "#84dbbf",
    brightYellow: "#f5dc9c",
    brightBlue: "#abdeff",
    brightMagenta: "#d6caff",
    brightCyan: "#8ee8ff",
    brightWhite: "#f6fbff",
  },
  "haibara-light": {
    background: "#faf7fa",
    foreground: "#30283c",
    cursor: "#794b73",
    cursorAccent: "#faf7fa",
    selectionBackground: "#e7d8eb",
    selectionInactiveBackground: "#efe6f0",
    black: "#382f43",
    red: "#b63956",
    green: "#257363",
    yellow: "#8e601d",
    blue: "#386699",
    magenta: "#794b73",
    cyan: "#276f82",
    white: "#685c74",
    brightBlack: "#75687e",
    brightRed: "#d3566f",
    brightGreen: "#35947f",
    brightYellow: "#b47f36",
    brightBlue: "#4d86bf",
    brightMagenta: "#906392",
    brightCyan: "#3892ad",
    brightWhite: "#54475e",
  },
};

export const TERMINAL_THEMES: Record<TerminalThemeMode, ITheme> = {
  ...BASE_TERMINAL_THEMES,
  "fate-kiritsugu": {
    ...BASE_TERMINAL_THEMES["kid-dark"],
    background: "#121316", foreground: "#e9e9ea", cursor: "#f4f4f5", cursorAccent: "#121316",
    selectionBackground: "#464951", selectionInactiveBackground: "#303137",
  },
  "fate-jeanne": {
    ...BASE_TERMINAL_THEMES["ink-light"],
    background: "#f4f6f9", foreground: "#293951", cursor: "#80612f", cursorAccent: "#ffffff",
    selectionBackground: "#d3e1f3", selectionInactiveBackground: "#e5ebf3",
  },
  "fate-jeanne-alter": {
    ...BASE_TERMINAL_THEMES["kid-dark"],
    background: "#1b1b23", foreground: "#e1dfe6", cursor: "#e99b9f", cursorAccent: "#1b1b23",
    selectionBackground: "#573c4b", selectionInactiveBackground: "#36313e",
  },
  "fate-saber": {
    ...BASE_TERMINAL_THEMES["ink-light"],
    background: "#f7f9ff", foreground: "#142e54", cursor: "#164d96", cursorAccent: "#ffffff",
    selectionBackground: "#c9dcf7", selectionInactiveBackground: "#e4edf9",
  },
  "fate-archer": {
    ...BASE_TERMINAL_THEMES["kid-dark"],
    background: "#151014", foreground: "#fff3df", cursor: "#ffac7f", cursorAccent: "#151014",
    selectionBackground: "#613732", selectionInactiveBackground: "#42272a",
  },
  "fate-gilgamesh": {
    ...BASE_TERMINAL_THEMES["kid-dark"],
    background: "#170f09", foreground: "#fff3d6", cursor: "#f9ce71", cursorAccent: "#170f09",
    selectionBackground: "#61421d", selectionInactiveBackground: "#402d18",
  },
  "fate-assassin": {
    ...BASE_TERMINAL_THEMES["kid-dark"],
    background: "#101225", foreground: "#f2f1ff", cursor: "#c4bbff", cursorAccent: "#101225",
    selectionBackground: "#443d74", selectionInactiveBackground: "#2a294c",
  },
  "fate-lancer": {
    ...BASE_TERMINAL_THEMES["kid-dark"],
    background: "#080f20", foreground: "#eef4ff", cursor: "#ff8395", cursorAccent: "#080f20",
    selectionBackground: "#59324b", selectionInactiveBackground: "#283458",
  },
  shinjuku: {
    ...BASE_TERMINAL_THEMES["kid-dark"],
    background: "#0b0d15", foreground: "#f4f3fa", cursor: "#a1caff", cursorAccent: "#080d17",
    selectionBackground: "#314668", selectionInactiveBackground: "#232e45",
  },
  "steins-alpha": {
    ...BASE_TERMINAL_THEMES["haibara-light"],
    background: "#fcf5eb", foreground: "#382422", cursor: "#a13f34", cursorAccent: "#fff8ef",
    selectionBackground: "#f5d4bf", selectionInactiveBackground: "#f2e2d5",
  },
  "steins-beta": {
    ...BASE_TERMINAL_THEMES["kid-dark"],
    background: "#0e1b20", foreground: "#e5f2e7", cursor: "#91dcc5", cursorAccent: "#0e1b20",
    selectionBackground: "#2a504b", selectionInactiveBackground: "#233838",
  },
  "steins-gate": {
    ...BASE_TERMINAL_THEMES["kid-dark"],
    background: "#151620", foreground: "#fff4de", cursor: "#f0cb92", cursorAccent: "#151620",
    selectionBackground: "#564338", selectionInactiveBackground: "#3e3536",
  },
};

const TERMINAL_MIN_CONTRAST: Record<TerminalThemeMode, number> = {
  "ink-dark": 3,
  "ink-light": 4.5,
  rainbow: 4.5,
  "gujian-dark": 3,
  "gujian-light": 4.5,
  "nanyuan-dark": 3,
  "nanyuan-light": 4.5,
  "zhaolie-dark": 3,
  "zhaolie-light": 4.5,
  "nyanko-light": 4.5,
  "nyanko-dark": 3,
  "kid-dark": 3,
  "haibara-light": 4.5,
  "fate-jeanne": 4.5,
  "fate-jeanne-alter": 4.5,
  "fate-saber": 4.5,
  "fate-kiritsugu": 4.5,
  "fate-archer": 4.5,
  "fate-gilgamesh": 4.5,
  "fate-assassin": 4.5,
  "fate-lancer": 4.5,
  shinjuku: 4.5,
  "steins-alpha": 4.5,
  "steins-beta": 4.5,
  "steins-gate": 4.5,
};

function currentTerminalThemeMode(): TerminalThemeMode {
  const theme = typeof document !== "undefined" ? document.documentElement?.dataset?.theme : undefined;
  return isThemePref(theme) ? theme : "ink-dark";
}

function hexColorToOscRgb(hex?: string): string | null {
  if (!hex) return null;
  const cleaned = hex.trim().replace(/^#/, "");
  if (!/^[0-9a-f]{6}$/i.test(cleaned)) return null;
  const r = cleaned.slice(0, 2).toLowerCase();
  const g = cleaned.slice(2, 4).toLowerCase();
  const b = cleaned.slice(4, 6).toLowerCase();
  return `rgb:${r}${r}/${g}${g}/${b}${b}`;
}

function applyTerminalTheme(terminal: Terminal, mode: TerminalThemeMode): void {
  terminal.options.theme = TERMINAL_THEMES[mode];
  terminal.options.minimumContrastRatio = TERMINAL_MIN_CONTRAST[mode];
}

function syncAllTerminalThemes(): void {
  const mode = currentTerminalThemeMode();
  for (const group of groups.values()) {
    for (const tab of group.peekTabs()) {
      if (!tab.disposed) applyTerminalTheme(tab.terminal, mode);
    }
  }
}

if (typeof document !== "undefined" && typeof MutationObserver !== "undefined" && document.documentElement) {
  const themeObserver = new MutationObserver(() => syncAllTerminalThemes());
  themeObserver.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-theme"],
  });
}

function normalizeInitCommand(command?: string): string {
  return (command ?? "").replace(/\r\n/g, "\n").replace(/\n+$/, "");
}

// Only an explicit new-terminal action can authorize automatic startup.
// A history selection, a missing snapshot or a reconnect never does.
let newRemoteTerminal: { target: string; threadId: string } | undefined;
export function noteNewRemoteTerminal(threadId: string) {
  const target = hostWindowTarget();
  if (target || isStarlinkActive()) newRemoteTerminal = { target, threadId };
}

type MirrorState = "missing" | "ambiguous" | "offline";
class MirrorUnavailable extends Error {
  constructor(readonly reason: MirrorState) {
    super(reason === "missing" ? "目标机终端未运行" :
      reason === "ambiguous" ? "无法确定对应的目标机终端" : "暂时无法连接目标机终端");
  }
}

// runtime_snapshot contains live PTYs. "running" means busy, not alive.
// An empty snapshot just after desktop restoration can precede PTY creation.
async function attachExisting(
  threadId: string, expected: TerminalCliKind | null | undefined, previousId: string | undefined,
  channel: Channel<TerminalEvent>, current: () => boolean,
): Promise<TerminalAttachInfo | undefined> {
  for (const delay of [0, 160, 480]) {
    if (delay) await new Promise(resolve => setTimeout(resolve, delay));
    if (!current()) return;
    const sessions = await terminalApi.snapshot();
    if (!current()) return;
    const sameThread = sessions.filter(item => item.threadId === threadId);
    const matches = sameThread.filter(item => item.id && (expected === undefined || (item.cliKind ?? null) === expected));
    const candidate = matches.find(item => item.id === previousId) ?? (matches.length === 1 ? matches[0] : null);
    if (!candidate) {
      if (sameThread.length) throw new MirrorUnavailable("ambiguous");
      continue;
    }
    try {
      return await terminalApi.attach(candidate.id, channel, threadId, expected);
    } catch (error) {
      // The process exited between snapshot and attach. Never retry writes.
      if (!isTerminalGoneError(error)) throw error;
    }
  }
  throw new MirrorUnavailable("missing");
}

function makeTab(threadId: string | null, cwd: string, name: string, options?: CreateTerminalTabOptions) {
  const id = newBrowserUuid();
  // Freeze intent before any asynchronous lookup. A disappearing desktop tab
  // must never turn a view request into a command to spawn a replacement.
  const target = untrack(hostWindowTarget);
  const newlyCreated = newRemoteTerminal?.threadId === threadId && newRemoteTerminal?.target === target;
  if (newlyCreated) newRemoteTerminal = undefined;
  const confirmed = !!options?.confirmedStart && !!threadId && untrack(() => canStartHistoryTerminal(threadId));
  // Publishing a freshly created tab may finish before the first mount.
  // Only the creating viewer consumes this one-time launch intent.
  let mirror = !!options?.attachOnly || (!!threadId && !newlyCreated && !confirmed &&
    (untrack(() => isHostWindowThread(threadId)) || !!target || untrack(isStarlinkActive)));
  const [mirrorState, setMirrorState] = createSignal<MirrorState | null>(null);
  // A stable label keeps shell OSC title/progress updates out of the tab bar.
  const title = () => name;
  const [status, setStatus] = createSignal<"starting" | "running" | "exited" | "error">("starting");
  const [error, setError] = createSignal("");
  const [cliReady, setCliReady] = createSignal(false);
  const themeMode = currentTerminalThemeMode();
  const terminal = new Terminal({
    cursorBlink: true,
    cursorStyle: "block",
    cursorInactiveStyle: "outline",
    fontSize: clampFontSize(options?.fontSize),
    fontWeight: "400",
    fontWeightBold: "600",
    lineHeight: 1.12,
    letterSpacing: 0,
    fontFamily: TERMINAL_FONT_FAMILY,
    customGlyphs: true,
    rescaleOverlappingGlyphs: true,
    drawBoldTextInBrightColors: false,
    macOptionIsMeta: true,
    scrollback: options?.altScreen ? 0 : 5000,
    screenReaderMode: false,
    minimumContrastRatio: TERMINAL_MIN_CONTRAST[themeMode],
    // Apply before open(): neither the initial frame nor retained tabs inherit stale theme colors.
    theme: TERMINAL_THEMES[themeMode],
  });
  const fit = new FitAddon(); terminal.loadAddon(fit);
  let ptySize: { cols: number; rows: number } | undefined;
  let resizePromise: Promise<void> | undefined;
  let inputTx: Promise<void> = Promise.resolve();
  let compGen = 0;
  let lastUserDataCompGen = 0;
  const normalizedInit = normalizeInitCommand(options?.initCommand);
  const tab = {
    id, threadId, cwd, terminal, fit, mirror, host: document.createElement("div"),
    title, status, setStatus, error, setError, cliReady, setCliReady,
    target, mirrorState, setMirrorState,
    /// 仅限本视图本次主动新建的远端终端首次自动发送草稿；重连、历史会话与复用终端一律禁止。
    allowInitialAutoSend: newlyCreated,
    hasStarted: false,
    needsReattachOnVisible: false,
    initCommand: normalizedInit,
    effectiveInitCommand: mirror ? "" : normalizedInit,
    allowResume: !!options?.allowResume,
    altScreen: !!options?.altScreen,
    initSent: false,
    initTimer: undefined as ReturnType<typeof setTimeout> | undefined,
    opened: false, disposed: false, ready: undefined as Promise<void> | undefined,
    attached: false,
    /// 后端分配的本视图编号；`undefined` 表示尚未拿到 `attached` 事件。
    viewerId: undefined as number | undefined,
    /// 启用的 PTY 是后端已有的（目标机正在跑）：绝不再注入 initCommand。
    attachedExisting: false,
    /// 非主视图：回放期间与平时都不应答终端查询，避免打断目标机 CLI。
    suppressAutoReplies: false,
    replaying: 0,
    attachGen: 0,
    /// 挂载前发现需要重绘（headless 复用/重连）：等 `attachTerminal` fit 完再消费。
    pendingRedraw: false,
    lastActiveAt: Date.now(),
    detachedAt: 0,
    cliKind: null as TerminalCliKind | null,
    channel: undefined as Channel<TerminalEvent> | undefined, input: Promise.resolve(), queuedInput: 0,
    composing: false,
    deferredFit: false,
    lastOutputAt: 0,
    lastResizeAt: 0,
    lastCancelAt: 0,
    lastInterruptAt: 0,
    lastControlReplyAt: 0,
    writeErrorSeq: 0,
    markCancelSent() {
      tab.lastCancelAt = Date.now();
      notifyTerminalCancelSent(tab.threadId);
    },
    getInputDiagnostics() {
      return {
        now: Date.now(),
        lastOutputAt: tab.lastOutputAt,
        lastResizeAt: tab.lastResizeAt,
        lastCancelAt: tab.lastCancelAt,
        lastControlReplyAt: tab.lastControlReplyAt,
        isConpty: tab.terminal.options.windowsPty?.backend === "conpty",
        sendFocusMode: !!tab.terminal.modes.sendFocusMode,
        bracketedPasteMode: !!tab.terminal.modes.bracketedPasteMode,
      };
    },
    runInputTx<T>(task: () => Promise<T>): Promise<T> {
      const next = inputTx.then(task, task);
      inputTx = next.then(() => undefined, () => undefined);
      return next;
    },
    async awaitWriteGuard(): Promise<void> {
      try {
        await tab.ready;
      } catch {
        return;
      }
      if (tab.disposed) return;
      if (resizePromise) {
        await Promise.race([
          resizePromise,
          new Promise<void>((resolve) => window.setTimeout(resolve, 200)),
        ]);
      }
      if (tab.disposed) return;
      const delayMs = computeTerminalWriteGuardDelayMs({
        now: Date.now(),
        lastCancelAt: tab.lastCancelAt,
        lastResizeAt: tab.lastResizeAt,
        lastControlReplyAt: tab.lastControlReplyAt,
      });
      if (delayMs > 0) {
        await new Promise<void>((resolve) => window.setTimeout(resolve, delayMs));
      }
    },
    beginComposition() {
      if (tab.disposed) return 0;
      tab.composing = true;
      compGen += 1;
      return compGen;
    },
    endComposition(gen: number, committed: string, onAfterFinish: () => void) {
      window.setTimeout(() => {
        if (tab.disposed) return;
        if (gen === compGen || gen === 0) {
          tab.composing = false;
          if (tab.deferredFit) {
            tab.deferredFit = false;
            onAfterFinish();
          }
        }
        if (
          gen > 0 &&
          committed.length > 0 &&
          lastUserDataCompGen < gen &&
          tab.status() === "running" &&
          !tab.terminal.options.disableStdin
        ) {
          send(new TextEncoder().encode(committed));
          if (tab.terminal.textarea && tab.terminal.textarea.value === committed) {
            tab.terminal.textarea.value = "";
          }
        }
      }, 0);
    },
    sendBytes: (_data: Uint8Array) => {},
    sendPrompt: async (
      _text: string,
      _options: TerminalWritePromptOptions,
    ): Promise<"sent" | "fallback" | "error"> => "fallback",
    setAltScreen(enabled: boolean) {
      if (tab.disposed) return;
      tab.altScreen = enabled;
      tab.host.classList.toggle("alt-screen", enabled);
      const targetScrollback = enabled ? 0 : 5000;
      if (terminal.options.scrollback !== targetScrollback) {
        terminal.options.scrollback = targetScrollback;
        if (enabled) terminal.scrollToBottom();
      }
      if (tab.opened) fitTerminal(tab);
    },
    scheduleInitCommand(delayMs: number) {
      if (!tab.effectiveInitCommand || tab.initSent || tab.disposed) return;
      if (tab.initTimer !== undefined) clearTimeout(tab.initTimer);
      tab.initTimer = setTimeout(() => {
        tab.initTimer = undefined;
        if (tab.disposed || tab.initSent || tab.status() !== "running") return;
        tab.initSent = true;
        const payload = tab.effectiveInitCommand.replace(/\n/g, "\r") + "\r";
        tab.sendBytes(new TextEncoder().encode(payload));
      }, delayMs);
    },
    adoptSessionIdentity(sessionId: string) {
      if (!sessionId || tab.id === sessionId) return;
      const previous = tab.id;
      tab.id = sessionId;
      // 临时 UUID 可能已被选为 tab 选中值，同步到后端真实 sessionId。
      for (const group of groups.values()) {
        if (untrack(() => group.activeId()) === previous) group.setActiveId(sessionId);
      }
    },
    /** 复用/重连到已有 PTY：尺寸不同先 resize，尺寸相同则主动 nudge 一次全屏重绘。 */
    requestReuseRedraw() {
      if (tab.disposed) return;
      const isCli = !!(tab.altScreen || tab.cliKind);
      if (!tab.attached) {
        if (isCli) tab.pendingRedraw = true;
        return;
      }
      if (!ptySize || terminal.cols !== ptySize.cols || terminal.rows !== ptySize.rows) {
        // 任何终端类型（含普通 Shell）都要先跟目标机对齐尺寸，resize 本身会触发 TUI 重画。
        void syncPtySize();
        return;
      }
      if (!isCli) return;
      void terminalApi.redraw?.(tab.id)?.catch(() => {});
    },
    /** `attachTerminal` fit 后消费挂载前挂起的重绘请求。 */
    consumePendingRedraw() {
      if (!tab.pendingRedraw) return;
      tab.pendingRedraw = false;
      tab.requestReuseRedraw();
    },
    syncReattachedSize(cols: number, rows: number) {
      if (tab.disposed) return;
      // 即使未挂载也先记住目标机真实尺寸：后续 consumePendingRedraw 依赖它对比。
      ptySize = { cols: cols || terminal.cols, rows: rows || terminal.rows };
      if (!tab.attached) return;
      void syncPtySize();
    },
    /** 统一绑定终端 channel：`attachGen` 让旧 channel 的残留帧无法乱入新视图。 */
    bindTerminalChannel(channel: Channel<TerminalEvent>, opts?: { resetOnFirstChunk?: boolean }) {
      tab.attachGen += 1;
      const gen = tab.attachGen;
      let resetPending = !!opts?.resetOnFirstChunk;
      if (tab.channel && "dispose" in tab.channel && typeof tab.channel.dispose === "function") tab.channel.dispose();
      tab.channel = channel;
      channel.onmessage = (event) => {
        if (tab.disposed || gen !== tab.attachGen || (mirror && hostWindowTarget() !== target)) return;
        if (event.type === "windowsPty") {
          // ConPTY repaints on resize, and older builds need different wrap handling.
          tab.terminal.options.windowsPty = { backend: "conpty", buildNumber: event.build ?? undefined };
        } else if (event.type === "attached") {
          tab.adoptSessionIdentity(event.sessionId);
          tab.viewerId = event.viewerId;
          tab.suppressAutoReplies = !event.primary;
        } else if (event.type === "role") {
          tab.suppressAutoReplies = !event.primary;
        } else if (event.type === "replay") {
          if (resetPending) {
            resetPending = false;
            tab.terminal.reset();
          }
          // 回放不走 ack，也不触发 initCommand。
          tab.replaying += 1;
          tab.terminal.write(Uint8Array.from(event.data), () => {
            tab.replaying = Math.max(0, tab.replaying - 1);
          });
        } else if (event.type === "data") {
          if (resetPending) {
            resetPending = false;
            tab.terminal.reset();
          }
          const now = Date.now();
          tab.lastOutputAt = now;
          tab.lastActiveAt = now;
          // xterm's streaming decoder preserves UTF-8 characters split across reads.
          tab.terminal.write(Uint8Array.from(event.data), () => {
            if (!tab.disposed && gen === tab.attachGen && tab.status() !== "exited") void terminalApi.ack(tab.id, event.data.length, tab.viewerId).catch((error) => {
              if (!tab.disposed && gen === tab.attachGen && tab.status() !== "exited") tab.setError(String(error));
            });
            if (tab.effectiveInitCommand && !tab.initSent) tab.scheduleInitCommand(150);
          });
        } else if (event.type === "detached") {
          tab.allowInitialAutoSend = false;
          if (mirror) {
            if (typeof document !== "undefined" && document.visibilityState === "hidden") {
              tab.needsReattachOnVisible = true;
              // 后台断流期间把 cliReady 置 false，防止排队消息在未重连 PTY 前误投递。
              tab.setCliReady(false);
            } else if (tab.attached || isThreadGuardedFromReclaim(tab.threadId)) {
              retryMirroredTerminal(tab);
            } else {
              tab.setCliReady(false);
              tab.setStatus("exited");
              setMirrorState("offline");
              tab.terminal.options.disableStdin = true;
            }
          } else {
            tab.setError(event.message);
          }
        } else if (event.type === "exit") {
          tab.allowInitialAutoSend = false;
          tab.needsReattachOnVisible = false;
          tab.setCliReady(false);
          tab.setStatus("exited");
          if (mirror) setMirrorState("missing");
          tab.terminal.options.disableStdin = true;
          tab.terminal.write(`\r\n[进程已退出，退出码 ${event.code ?? "未知"}]\r\n`);
          if (tab.threadId) {
            clearTerminalCliPhase(tab.threadId);
            resetBriefSentRevision(tab.threadId);
          }
        } else {
          tab.setError(event.message);
        }
      };
    },
    async startPty(channel: Channel<TerminalEvent>): Promise<void> {
      const { cols, rows } = terminal;
      let created: TerminalCreateInfo | void;
      if (mirror) {
        const gen = tab.attachGen;
        const current = () => !tab.disposed && gen === tab.attachGen && !!target && hostWindowTarget() === target;
        if (!threadId || !current()) throw new MirrorUnavailable("offline");
        const attached = await attachExisting(threadId, options?.expectedCli, (tab.attachedExisting || tab.hasStarted) ? tab.id : undefined, channel, current);
        if (!attached || !current()) {
          if (attached && target === hostWindowTarget() && tab.viewerId !== attached.viewerId) {
            await terminalApi.detach(attached.sessionId, attached.viewerId).catch(() => {});
          }
          return;
        }
        created = { ...attached, reused: true };
      } else {
        if (target && target !== hostWindowTarget()) throw new Error("目标机已切换");
        created = await terminalApi.create(
          tab.id, threadId, cwd, cols, rows, channel, tab.initCommand || null, tab.allowResume,
        );
        // Creation was a one-time explicit action. Once it succeeds, the
        // original web viewer has exactly the same reconnect/exit semantics.
        if (target && threadId) tab.mirror = mirror = true;
      }
      if (tab.disposed || terminal.options.disableStdin) return;
      if (created?.sessionId) {
        tab.adoptSessionIdentity(created.sessionId);
        if (typeof created.viewerId === "number") tab.viewerId = created.viewerId;
        if (typeof created.primary === "boolean") tab.suppressAutoReplies = !created.primary;
      }
      if (created?.reused) {
        // 已有 PTY：直接当运行中，绝不重发 initCommand 或自动发送首轮草稿（否则会打断对端）。
        tab.allowInitialAutoSend = false;
        tab.attachedExisting = true;
        tab.hasStarted = true;
        tab.needsReattachOnVisible = false;
        tab.effectiveInitCommand = "";
        tab.initSent = true;
        if (created.cliKind === "antigravity" || created.cliKind === "devin" || created.cliKind === "codex") {
          tab.cliKind = created.cliKind;
        }
        if (created.altScreen && !tab.altScreen) tab.setAltScreen(true);
        ptySize = { cols: created.cols ?? cols, rows: created.rows ?? rows };
        tab.lastActiveAt = Date.now();
        setStatus("running");
        if (threadId && tab.cliKind) syncInitialCliReady(threadId, tab);
        // 未挂载（headless）时不要拿 80×24 去改目标机尺寸；同尺寸时 nudge 一次重绘。
        tab.requestReuseRedraw();
        scheduleTerminalReclaim(5_000);
        return;
      }
      if (created && typeof created.initCommand === "string") {
        tab.effectiveInitCommand = normalizeInitCommand(created.initCommand);
      }
      if (created?.cliKind === "antigravity" || created?.cliKind === "devin" || created?.cliKind === "codex") {
        tab.cliKind = created.cliKind;
      }
      if (created?.altScreen && !tab.altScreen) {
        tab.setAltScreen(true);
      }
      ptySize = { cols, rows };
      tab.hasStarted = true;
      tab.needsReattachOnVisible = false;
      tab.lastActiveAt = Date.now();
      setStatus("running");
      if (threadId && tab.cliKind) syncInitialCliReady(threadId, tab);
      // Don't gate input on resize: ConPTY can wait for a cursor reply.
      void syncPtySize();
      tab.scheduleInitCommand(600);
      scheduleTerminalReclaim(5_000);
    },
  };
  function syncPtySize(): Promise<void> {
    if (resizePromise) return resizePromise;
    resizePromise = (async () => {
      // Native resize calls can complete out of order; only send the latest size after each one finishes.
      while (ptySize && !tab.disposed && !terminal.options.disableStdin && (!mirror || status() === "running")) {
        const { cols, rows } = terminal;
        if (cols === ptySize.cols && rows === ptySize.rows) break;
        const gen = tab.attachGen;
        try {
          await terminalApi.resize(tab.id, cols, rows);
          if (tab.disposed || gen !== tab.attachGen) break;
          ptySize = { cols, rows };
          tab.lastResizeAt = Date.now();
          if (status() === "running" && error()) setError("");
        } catch (error) {
          if (!tab.disposed && gen === tab.attachGen && !terminal.options.disableStdin) setError(String(error));
          if (cols === terminal.cols && rows === terminal.rows) break;
        }
      }
    })().finally(() => {
      resizePromise = undefined;
    });
    return resizePromise;
  }
  tab.host.className = tab.altScreen
    ? "workspace-terminal-instance alt-screen"
    : "workspace-terminal-instance";
  const send = (data: Uint8Array) => {
    if (mirror && status() !== "running") return;
    const generation = tab.attachGen;
    if (tab.disposed || status() === "exited" || status() === "error") return;
    tab.lastActiveAt = Date.now();
    if (tab.queuedInput + data.length > 1024 * 1024) {
      tab.writeErrorSeq += 1;
      setError("输入队列已满，请分段粘贴。");
      return;
    }
    const kind = classifyTerminalOutboundBytes(data);
    if (kind === "bareEsc") {
      tab.lastCancelAt = Date.now();
      notifyTerminalCancelSent(tab.threadId);
    }
    else if (kind === "controlReply") tab.lastControlReplyAt = Date.now();
    else if (kind === "userText") lastUserDataCompGen = compGen;
    if (data.length === 1 && data[0] === 0x03) {
      tab.lastInterruptAt = Date.now();
      notifyTerminalCancelSent(tab.threadId);
    }
    tab.queuedInput += data.length;
    // Serialize IPC to retain keystroke/paste order even when the native writer blocks.
    tab.input = tab.input.then(async () => {
      await tab.ready;
      if (kind === "userText" && !tab.disposed) {
        const now = Date.now();
        const escWait =
          tab.lastCancelAt > 0
            ? Math.min(120, Math.max(0, tab.lastCancelAt + Math.min(120, TERMINAL_ESC_GUARD_MS) - now))
            : 0;
        const replyWait =
          tab.lastControlReplyAt > 0
            ? Math.min(35, Math.max(0, tab.lastControlReplyAt + Math.min(35, TERMINAL_CONTROL_REPLY_GUARD_MS) - now))
            : 0;
        const inlineWait = Math.max(escWait, replyWait);
        if (inlineWait > 0) {
          await new Promise<void>((resolve) => window.setTimeout(resolve, inlineWait));
        }
      }
      for (let offset = 0; offset < data.length && !tab.disposed; offset += 32768) {
        if (mirror && (tab.attachGen !== generation || hostWindowTarget() !== target)) return;
        await terminalApi.write(tab.id, Array.from(data.subarray(offset, offset + 32768)));
      }
      if (!tab.disposed && status() === "running" && error()) setError("");
    }).catch(error => {
      tab.writeErrorSeq += 1;
      if (!tab.disposed && status() !== "exited") setError(String(error));
    })
      .finally(() => { tab.queuedInput -= data.length; });
  };
  tab.sendBytes = send;
  tab.sendPrompt = async (text, opts) => {
    const canUseBackend =
      typeof terminalApi.writePrompt === "function" &&
      (terminalApi.write === defaultTerminalWrite ||
        terminalApi.writePrompt !== defaultTerminalWritePrompt);
    if (!canUseBackend) return "fallback";
    if (tab.disposed || status() === "exited" || status() === "error") return "error";
    tab.lastActiveAt = Date.now();
    const generation = tab.attachGen;
    let outcome: "sent" | "fallback" | "error" = "sent";
    tab.input = tab.input.then(async () => {
      await tab.ready;
      if (tab.disposed || status() === "exited" || status() === "error" ||
          (mirror && (generation !== tab.attachGen || hostWindowTarget() !== target))) {
        outcome = "error";
        return;
      }
      await terminalApi.writePrompt(tab.id, text, opts);
      if (!tab.disposed && status() === "running" && error()) setError("");
    }).catch((err) => {
      const msg = String(err);
      // 兼容连接旧版 Starlink 主机（尚未注册 terminal_write_prompt 命令）：静默退回旧版分块写入。
      if (/terminal_write_prompt/i.test(msg) && /not\s+found|unknown/i.test(msg)) {
        outcome = "fallback";
        return;
      }
      outcome = "error";
      tab.writeErrorSeq += 1;
      if (!tab.disposed && status() !== "exited") setError(msg);
    });
    await tab.input;
    return outcome;
  };
  terminal.onData((data) => {
    const bytes = new TextEncoder().encode(data);
    // 次视图或回放期间的自动应答会作为裸 ESC 注入目标机 CLI stdin，直接丢弃。
    if ((tab.replaying > 0 || tab.suppressAutoReplies) && isTerminalAutoReplyBytes(bytes)) return;
    send(bytes);
  });
  terminal.onBinary(data => send(Uint8Array.from(data, char => char.charCodeAt(0))));
  terminal.onResize(() => { void syncPtySize(); });
  // 响应 OSC 10（前景色）/ OSC 11（背景色）查询，让 Devin CLI 等 TUI 正确感知 Nova 当前浅/深色主题。
  terminal.parser.registerOscHandler(10, (data) => {
    if (data.trim() !== "?") return false;
    if (tab.replaying > 0 || tab.suppressAutoReplies) return true;
    const rgb = hexColorToOscRgb(TERMINAL_THEMES[currentTerminalThemeMode()]?.foreground);
    if (!rgb) return false;
    send(new TextEncoder().encode(`\x1b]10;${rgb}\x1b\\`));
    return true;
  });
  terminal.parser.registerOscHandler(11, (data) => {
    if (data.trim() !== "?") return false;
    if (tab.replaying > 0 || tab.suppressAutoReplies) return true;
    const rgb = hexColorToOscRgb(TERMINAL_THEMES[currentTerminalThemeMode()]?.background);
    if (!rgb) return false;
    send(new TextEncoder().encode(`\x1b]11;${rgb}\x1b\\`));
    return true;
  });
  // Write-only OSC 52 clipboard handler so altscreen TUIs (e.g. agy) can copy text via terminal escape sequences.
  terminal.parser.registerOscHandler(52, (data) => {
    const sep = data.indexOf(";");
    if (sep < 0) return false;
    const payload = data.slice(sep + 1).trim();
    if (!payload || payload === "?" || !navigator.clipboard?.writeText) return false;
    try {
      const binary = atob(payload);
      const bytes = new Uint8Array(binary.length);
      for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
      const text = new TextDecoder("utf-8").decode(bytes);
      void navigator.clipboard.writeText(text).catch(() => {});
      return true;
    } catch {
      return false;
    }
  });
  terminal.attachCustomKeyEventHandler(event => {
    if (event.defaultPrevented) return false;
    // Never intercept IME composition keys (e.g. CJK input Enter/Backspace/candidates).
    if (event.isComposing || event.keyCode === 229) return true;
    const key = event.key.toLowerCase();
    const copyMod = !event.altKey && ((event.ctrlKey && !event.metaKey) || (event.metaKey && !event.ctrlKey && !event.shiftKey));
    if (copyMod && key === "c" && terminal.hasSelection() && navigator.clipboard) {
      if (event.type === "keydown") {
        event.preventDefault();
        void navigator.clipboard.writeText(terminal.getSelection())
          .then(() => terminal.clearSelection())
          .catch(error => setError(String(error)));
      }
      return false;
    }
    const pasteMod = !event.altKey && ((event.ctrlKey && !event.metaKey) || (event.metaKey && !event.ctrlKey && !event.shiftKey));
    if (pasteMod && key === "v" && navigator.clipboard) {
      if (event.type === "keydown") {
        event.preventDefault();
        const plainCtrlV = event.ctrlKey && !event.shiftKey && !event.metaKey;
        void navigator.clipboard.readText()
          .then(text => {
            if (tab.disposed) return;
            if (text) terminal.paste(text);
            else if (plainCtrlV) send(new Uint8Array([0x16]));
          })
          .catch(error => setError(String(error)));
      }
      return false;
    }
    // Shift+Enter inserts a soft newline (ESC + CR) in TUI inputs like agy / claude / codex.
    if (!event.ctrlKey && !event.altKey && !event.metaKey && event.shiftKey && event.key === "Enter") {
      if (event.type === "keydown") {
        event.preventDefault();
        send(new Uint8Array([0x1b, 0x0d]));
      }
      return false;
    }
    // Ctrl+Backspace deletes the previous word (Ctrl+W) in TUI/shell prompts.
    if (event.ctrlKey && !event.shiftKey && !event.altKey && !event.metaKey && event.key === "Backspace") {
      if (event.type === "keydown") {
        event.preventDefault();
        send(new Uint8Array([0x17]));
      }
      return false;
    }
    return true;
  });
  return tab;
}
export type TerminalTab = ReturnType<typeof makeTab>;
export function createTerminalTab(
  group: TerminalGroup,
  threadId: string | null,
  cwd: string,
  options?: CreateTerminalTabOptions,
): TerminalTab {
  if ([...groups.values()].reduce((n, value) => n + value.peekTabs().length, 0) >= 32) {
    // 撞到硬上限前，先释放后台已退出/报错的无效标签，避免僵尸标签占满配额。
    for (const g of groups.values()) {
      for (const item of [...g.peekTabs()]) {
        const st = untrack(item.status);
        if (!item.disposed && !item.attached && (st === "exited" || st === "error")) {
          void closeTerminalTab(g, item).catch(() => {});
        }
      }
    }
  }
  if ([...groups.values()].reduce((n, value) => n + value.peekTabs().length, 0) >= 32)
    throw new Error("最多保留 32 个终端标签，请先关闭不用的标签。");
  const names = new Set(group.peekTabs().map(tab => tab.title()));
  let index = 1; while (names.has(`终端 ${index}`)) index++;
  const tab = makeTab(threadId, cwd, `终端 ${index}`, options);
  if (threadId) resetBriefSentRevision(threadId);
  group.setTabs(tabs => [...tabs, tab]); group.setActiveId(tab.id);
  return tab;
}
function fitTerminal(tab: TerminalTab): void {
  if (tab.disposed || !tab.opened || document.hidden || !tab.host.isConnected || !tab.host.clientWidth || !tab.host.clientHeight) return;
  if (tab.composing) {
    tab.deferredFit = true;
    return;
  }
  const size = tab.fit.proposeDimensions();
  // shortcut: skip clamped 2-column/1-row fits, revisit when FitAddon exposes unclamped dimensions.
  if (!size || !Number.isInteger(size.cols) || !Number.isInteger(size.rows) || size.cols <= 2 || size.rows <= 1) return;
  const { terminal } = tab;
  // shortcut: xterm 5 has no public viewport resync for same-size restores, revisit this hook when upgrading xterm.
  const viewport = (terminal as Terminal & {
    _core?: { viewport?: { _ignoreNextScrollEvent: boolean; syncScrollArea?(immediate: boolean): void } };
  })._core?.viewport;
  if (viewport?.syncScrollArea) viewport._ignoreNextScrollEvent = false;
  if (size.cols !== terminal.cols || size.rows !== terminal.rows) {
    const buffer = terminal.buffer.active;
    const top = buffer.viewportY;
    const following = top >= buffer.baseY;
    const cursor = buffer.baseY + buffer.cursorY;
    // Resizing can shift the viewport even when the line being read is still in scrollback.
    const anchor = following ? undefined : terminal.registerMarker(top - cursor);
    // If wider reflow removes a continuation row, fall back to the start of its wrapped line.
    let start = top;
    if (anchor && size.cols > terminal.cols) {
      while (start > 0 && buffer.getLine(start)?.isWrapped) start--;
    }
    const wrapAnchor = start === top ? undefined : terminal.registerMarker(start - cursor);
    terminal.resize(size.cols, size.rows);
    if (following) terminal.scrollToBottom();
    else if (anchor) terminal.scrollToLine(Math.max(0, anchor.isDisposed ? wrapAnchor?.line ?? 0 : anchor.line));
    anchor?.dispose();
    wrapAnchor?.dispose();
  }
  viewport?.syncScrollArea?.(true);
}

export function setTerminalGroupFontSize(group: TerminalGroup, fontSize: number): void {
  const next = clampFontSize(fontSize);
  for (const tab of group.peekTabs()) {
    if (tab.disposed || tab.terminal.options.fontSize === next) continue;
    tab.terminal.options.fontSize = next;
    fitTerminal(tab);
  }
}
export interface AttachTerminalOptions {
  autoFocus?: boolean;
  /** 画中画预览态：锁定逻辑列行（默认 104×30），跳过 CSS transform 缩放下的 FitAddon 误测，绝不压碎 PTY 尺寸。 */
  freezeFit?: boolean;
}

const PIP_DEFAULT_COLS = 104;
const PIP_DEFAULT_ROWS = 30;

/** Remount the same instance; hiding the panel never restarts the shell. */
export function attachTerminal(
  tab: TerminalTab,
  parent: HTMLElement,
  autoFocusOrOptions: boolean | AttachTerminalOptions = true,
): () => void {
  const opts: AttachTerminalOptions =
    typeof autoFocusOrOptions === "boolean"
      ? { autoFocus: autoFocusOrOptions, freezeFit: false }
      : autoFocusOrOptions;
  const autoFocus = opts.autoFocus ?? !opts.freezeFit;
  const freezeFit = Boolean(opts.freezeFit);
  tab.attached = true;
  tab.lastActiveAt = Date.now();
  parent.append(tab.host);
  applyTerminalTheme(tab.terminal, currentTerminalThemeMode());
  if (!tab.opened) {
    tab.terminal.open(tab.host);
    tab.opened = true;
    const textarea = tab.terminal.textarea;
    if (textarea) {
      let activeCompGen = 0;
      const onCompositionStart = () => {
        activeCompGen = tab.beginComposition();
      };
      const onCompositionEnd = (event: CompositionEvent) => {
        const gen = activeCompGen;
        activeCompGen = 0;
        const committed = typeof event.data === "string" ? event.data : "";
        tab.endComposition(gen, committed, () => {
          if (!freezeFit) fitTerminal(tab);
        });
      };
      textarea.addEventListener("compositionstart", onCompositionStart);
      textarea.addEventListener("compositionend", onCompositionEnd);
    }
  }
  const resetHorizontalScroll = () => {
    if (parent.scrollLeft !== 0) parent.scrollLeft = 0;
    if (tab.host.scrollLeft !== 0) tab.host.scrollLeft = 0;
    const xtermEl = tab.host.querySelector<HTMLElement>(".xterm");
    if (xtermEl && xtermEl.scrollLeft !== 0) xtermEl.scrollLeft = 0;
    const viewportEl = tab.host.querySelector<HTMLElement>(".xterm-viewport");
    if (viewportEl && viewportEl.scrollLeft !== 0) viewportEl.scrollLeft = 0;
  };
  const fit = () => {
    resetHorizontalScroll();
    if (freezeFit) {
      if (tab.terminal.cols < 60 || tab.terminal.rows < 16) {
        tab.terminal.resize(PIP_DEFAULT_COLS, PIP_DEFAULT_ROWS);
      }
      resetHorizontalScroll();
      return;
    }
    const core = (tab.terminal as Terminal & {
      _core?: { _charSizeService?: { measure?: () => void } };
    })._core;
    core?._charSizeService?.measure?.();
    fitTerminal(tab);
    resetHorizontalScroll();
  };
  if (!tab.ready) {
    // Size a new PTY before spawn; in PiP mode use clean desktop cols/rows instead of scaled measurements.
    if (freezeFit) {
      if (tab.terminal.cols !== PIP_DEFAULT_COLS || tab.terminal.rows !== PIP_DEFAULT_ROWS) {
        tab.terminal.resize(PIP_DEFAULT_COLS, PIP_DEFAULT_ROWS);
      }
    } else {
      fit();
    }
    void ensureTerminalTabStarted(tab).catch(() => {});
  }
  let frame = requestAnimationFrame(() => {
    fit();
    if (freezeFit && tab.opened && !tab.disposed && tab.terminal.rows > 0) {
      tab.terminal.refresh(0, tab.terminal.rows - 1);
    }
    // headless 期间复用的 PTY 已写好回放，但空闲 TUI 不会自己重画。
    tab.consumePendingRedraw();
    if (autoFocus && !freezeFit && !document.hidden && !tab.disposed) tab.terminal.focus();
  });
  const scheduleFit = () => { cancelAnimationFrame(frame); frame = requestAnimationFrame(fit); };
  const wheelState: AltScreenWheelState = { accumPx: 0, lastAt: 0 };
  const onAltScreenWheel = (event: WheelEvent) => {
    if (
      !tab.altScreen ||
      tab.disposed ||
      tab.status() !== "running" ||
      tab.terminal.options.disableStdin ||
      tab.terminal.modes.mouseTrackingMode !== "none" ||
      event.ctrlKey ||
      event.metaKey ||
      event.altKey ||
      Math.abs(event.deltaY) === 0 ||
      Math.abs(event.deltaY) < Math.abs(event.deltaX)
    ) {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    const steps = consumeAltScreenWheelDelta(wheelState, {
      deltaY: event.deltaY,
      deltaMode: event.deltaMode,
      now: Date.now(),
    });
    if (steps === 0) return;
    const seq = steps < 0 ? ALT_SCREEN_SCROLL_UP_BYTES : ALT_SCREEN_SCROLL_DOWN_BYTES;
    const count = Math.abs(steps);
    for (let i = 0; i < count; i += 1) {
      tab.sendBytes(seq);
    }
  };
  const observer = new ResizeObserver(scheduleFit);
  observer.observe(tab.host);
  tab.host.addEventListener("wheel", onAltScreenWheel, { passive: false, capture: true });
  parent.addEventListener("scroll", resetHorizontalScroll);
  tab.host.addEventListener("scroll", resetHorizontalScroll);
  document.addEventListener("visibilitychange", scheduleFit);
  window.addEventListener("focus", scheduleFit);
  let detached = false;
  void document.fonts?.ready.then(() => {
    if (detached || tab.disposed || freezeFit) return;
    const core = (tab.terminal as Terminal & {
      _core?: { _charSizeService?: { measure?: () => void } };
    })._core;
    core?._charSizeService?.measure?.();
    fit();
  });
  return () => {
    detached = true;
    tab.attached = false;
    const now = Date.now();
    tab.detachedAt = now;
    tab.lastActiveAt = now;
    cancelAnimationFrame(frame);
    observer.disconnect();
    tab.host.removeEventListener("wheel", onAltScreenWheel, { capture: true });
    parent.removeEventListener("scroll", resetHorizontalScroll);
    tab.host.removeEventListener("scroll", resetHorizontalScroll);
    document.removeEventListener("visibilitychange", scheduleFit);
    window.removeEventListener("focus", scheduleFit);
    tab.host.remove();
  };
}
export async function closeTerminalTab(
  group: TerminalGroup,
  tab: TerminalTab,
  options?: { detachOnly?: boolean },
): Promise<void> {
  if (tab.disposed) return;
  tab.disposed = true;
  if (tab.channel && "dispose" in tab.channel && typeof tab.channel.dispose === "function") tab.channel.dispose();
  if (tab.initTimer !== undefined) {
    clearTimeout(tab.initTimer);
    tab.initTimer = undefined;
  }
  const tabs = typeof group.peekTabs === "function" ? group.peekTabs() : group.tabs(), index = tabs.indexOf(tab);
  const remaining = tabs.filter(item => !item.disposed);
  group.setTabs(remaining);
  if (tab.threadId && !remaining.some(item => item.threadId === tab.threadId)) {
    clearTerminalCliPhase(tab.threadId);
  }
  if (!remaining.some(item => item.id === group.activeId())) group.setActiveId(remaining[Math.min(index, remaining.length - 1)]?.id ?? "");
  tab.terminal.dispose(); tab.host.remove();
  if (tab.ready) {
    // Close during spawn must not orphan a process that has not appeared yet.
    try { await tab.ready; } catch { /* create can fail after allocation */ }
    if (tab.mirror || options?.detachOnly) {
      // 只解绑本视图：对端机器上正在跑的 CLI 必须继续活着。
      if (tab.viewerId != null) await terminalApi.detach(tab.id, tab.viewerId).catch(() => {});
    } else {
      await terminalApi.close(tab.id);
    }
  }
}
export async function closeTerminalGroup(key: string): Promise<void> {
  const group = groups.get(key);
  if (!group) return;
  groups.delete(key);
  await Promise.all([...group.peekTabs()].map(tab => closeTerminalTab(group, tab)));
}

function encodeBracketedPasteChunks(text: string, maxCharsPerChunk = 1024): Uint8Array[] {
  const enc = new TextEncoder();
  const chars = Array.from(sanitizeTerminalPromptText(text));
  if (chars.length === 0) return [];
  const total = Math.ceil(chars.length / maxCharsPerChunk);
  const chunks: Uint8Array[] = [];
  for (let i = 0; i < total; i++) {
    const slice = chars.slice(i * maxCharsPerChunk, (i + 1) * maxCharsPerChunk).join("");
    const prefix = i === 0 ? "\x1b[200~" : "";
    const suffix = i === total - 1 ? "\x1b[201~" : "";
    chunks.push(enc.encode(`${prefix}${slice}${suffix}`));
  }
  return chunks;
}

/**
 * 向运行中的终端发送一段文本：
 * - Codex CLI 始终走 UTF-8 安全分块 bracketed paste（`\x1b[200~...\x1b[201~`），多行不误触发回车；
 * - 非 Windows ConPTY 且终端开启 bracketed paste（如 Unix PTY）时，走原生 `terminal.paste`；
 * - Windows ConPTY（ReadConsoleInputW 会把 bracketed paste 内的 CR 误判为直接回车提交）
 *   或未开启 bracketed paste 时，将换行编码为独立原子 `[0x1b, 0x0d]` 软换行分块写入，
 *   避免多行与附件路径被首行换行提前提交；
 * - 可选在写入队列排空并稍作缓冲后自动发送回车提交。
 */
export async function sendTerminalInput(
  tab: TerminalTab,
  text: string,
  options?: {
    submit?: boolean | "steer";
    useTerminalPaste?: boolean;
    skipTx?: boolean;
    allowEditorFastPath?: boolean | (() => boolean);
    beforeText?: () => Promise<string | null>;
  },
): Promise<boolean> {
  const generation = tab.attachGen;
  const execute = async () => {
    // 仅以本次写入期间是否产生新 write 错误判失败，避免历史偶发剪贴板/resize 报错永久锁死后续发送。
    const hasWriteSeq = typeof tab.writeErrorSeq === "number";
    const startWriteErrorSeq = hasWriteSeq ? tab.writeErrorSeq : 0;
    const ready = () =>
      !tab.disposed &&
      (!tab.mirror || generation === tab.attachGen) &&
      tab.status() === "running" &&
      !tab.terminal.options.disableStdin &&
      (hasWriteSeq ? tab.writeErrorSeq === startWriteErrorSeq : !tab.error());
    if (!ready()) return false;
    if (!options?.skipTx && tab.awaitWriteGuard) {
      await tab.awaitWriteGuard();
      if (!ready()) return false;
    }
    let effectiveText = text;
    if (options?.beforeText) {
      await tab.input;
      if (!ready()) return false;
      const resolved = await options.beforeText();
      if (!ready() || resolved === null) return false;
      effectiveText = resolved;
    }
    const normalized = effectiveText.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
    const isWindowsConpty = tab.terminal.options.windowsPty?.backend === "conpty";
    const submitMode: TerminalPromptSubmitMode =
      options?.submit === false ? "none" : options?.submit === "steer" ? "steer" : "enter";
    const allowEditorFastPath =
      typeof options?.allowEditorFastPath === "function"
        ? options.allowEditorFastPath()
        : (options?.allowEditorFastPath ?? true);
    if (
      !options?.useTerminalPaste &&
      typeof tab.sendPrompt === "function" &&
      (normalized.length > 0 || submitMode !== "none")
    ) {
      const useBracketedPaste =
        tab.cliKind === "codex" || (!isWindowsConpty && !!tab.terminal.modes.bracketedPasteMode);
      const outcome = await tab.sendPrompt(normalized, {
        submit: submitMode,
        useBracketedPaste,
        allowEditorFastPath,
      });
      // `outcome === "sent"` 表示目标机 `terminal_write_prompt` 已成功返回；
      // 即使并发重连递增了 `attachGen`，也不应误判发送失败导致队列重复或跳项。
      if (outcome === "sent") return true;
      if (outcome === "error") return false;
    }
    const sleep = (ms: number) => new Promise<void>((resolve) => window.setTimeout(resolve, ms));
    if (normalized.length > 0) {
      if (tab.cliKind === "codex") {
        const chunks = encodeBracketedPasteChunks(normalized, isWindowsConpty ? 128 : 1024);
        for (let i = 0; i < chunks.length; i++) {
          tab.sendBytes(chunks[i]);
          await tab.input;
          if (!ready()) return false;
          if (isWindowsConpty && i < chunks.length - 1) {
            await sleep(6);
            if (!ready()) return false;
          }
        }
      } else if (options?.useTerminalPaste || (!isWindowsConpty && tab.terminal.modes.bracketedPasteMode)) {
        tab.terminal.paste(sanitizeTerminalPromptText(normalized));
      } else {
        const chunks = encodeSoftMultilineTerminalChunks(normalized, isWindowsConpty ? 256 : 4096);
        for (let i = 0; i < chunks.length; i++) {
          const chunk = chunks[i];
          const isSoftNewline = chunk.length === 2 && chunk[0] === 0x1b && chunk[1] === 0x0d;
          if (isSoftNewline && i > 0) {
            await sleep(16);
            if (!ready()) return false;
          }
          tab.sendBytes(chunk);
          await tab.input;
          if (!ready()) return false;
          if (i < chunks.length - 1) {
            const pauseMs = isSoftNewline ? 24 : (isWindowsConpty ? 8 : 0);
            if (pauseMs > 0) {
              await sleep(pauseMs);
              if (!ready()) return false;
            }
          }
        }
      }
    }
    await tab.input;
    if (!ready()) return false;
    if (options?.submit !== false) {
      if ((tab.cliKind === "devin" || tab.cliKind === "codex" || tab.cliKind === "antigravity") && normalized) {
        // PTY 写完不代表 CLI 已消费粘贴；等输入框重绘趋稳，再单独发一次 Enter/Alt+M。
        const settleOpts =
          options?.submit === "steer"
            ? { minDelayMs: 100, quietMs: 75, maxWaitMs: 320, isCancelled: () => !ready() }
            : { minDelayMs: 120, quietMs: 90, maxWaitMs: 900, isCancelled: () => !ready() };
        if (!await waitForTerminalIdleSettle(tab, settleOpts)) return false;
      } else {
        await sleep(Math.min(240, 100 + Math.floor(normalized.length / 2000) * 20));
      }
      if (!ready()) return false;
      const submitBytes =
        options?.submit === "steer" && tab.cliKind !== "devin" && tab.cliKind !== "codex"
          ? new Uint8Array([0x1b, 0x6d])
          : new Uint8Array([0x0d]);
      tab.sendBytes(submitBytes);
      await tab.input;
    }
    return ready();
  };
  if (options?.skipTx || !tab.runInputTx) {
    return execute();
  }
  return tab.runInputTx(execute);
}

/** 向运行中的终端发送 Esc 中断信号（反重力 CLI 发送单次 Esc；Devin CLI 按其键位发送两次 Esc）。 */
export function sendTerminalCancel(tab: TerminalTab): boolean {
  if (tab.disposed || tab.status() !== "running" || tab.terminal.options.disableStdin) {
    return false;
  }
  tab.markCancelSent?.();
  if (tab.cliKind === "devin") {
    void sendTerminalKeySteps(tab, buildDevinCancelSteps());
    return true;
  }
  tab.sendBytes(new Uint8Array([0x1b]));
  return true;
}

/** 按序向运行中的终端发送按键步骤序列（用于驱动 CLI 交互式提问等 TUI 状态机）。 */
export async function sendTerminalKeySteps(
  tab: TerminalTab,
  steps: TerminalKeyStep[],
): Promise<boolean> {
  return tab.runInputTx(async () => {
    const hasWriteSeq = typeof tab.writeErrorSeq === "number";
    const startWriteErrorSeq = hasWriteSeq ? tab.writeErrorSeq : 0;
    const ready = () =>
      !tab.disposed &&
      tab.status() === "running" &&
      !tab.terminal.options.disableStdin &&
      (hasWriteSeq ? tab.writeErrorSeq === startWriteErrorSeq : !tab.error());
    if (!ready()) return false;
    await tab.awaitWriteGuard();
    if (!ready()) return false;
    for (let i = 0; i < steps.length; i++) {
      const step = steps[i];
      if (!ready()) return false;
      if (step.kind === "bytes") {
        if (step.bytes.length > 0) {
          tab.sendBytes(step.bytes);
          await tab.input;
        }
      } else {
        const ok = await sendTerminalInput(tab, step.text, {
          submit: false,
          useTerminalPaste: false,
          skipTx: true,
          allowEditorFastPath: false,
        });
        if (!ok) return false;
      }
      if (!ready()) return false;
      const delayMs = step.delayAfterMs ?? 0;
      if (delayMs > 0 && i < steps.length - 1) {
        const needsSettle =
          tab.lastOutputAt > 0 &&
          ((step.kind === "text" && step.text.length > 0) || delayMs >= 140);
        if (needsSettle) {
          const settled = await waitForTerminalIdleSettle(tab, {
            minDelayMs: delayMs,
            quietMs: 55,
            maxWaitMs: Math.max(450, delayMs),
            isCancelled: () => !ready(),
          });
          if (!settled || !ready()) return false;
        } else {
          await new Promise<void>((resolve) => window.setTimeout(resolve, delayMs));
          if (!ready()) return false;
        }
      }
    }
    return ready();
  });
}

/** 向运行中的终端发送 Alt+S（0x1b 0x73）以在反重力 CLI 中打开/关闭蜂群看板。 */
export async function sendTerminalSwarmBoardToggle(tab: TerminalTab): Promise<boolean> {
  return sendTerminalKeySteps(tab, [{ kind: "bytes", bytes: AGY_SWARM_BOARD_SHORTCUT_BYTES }]);
}

/** 等待 CLI 进入空闲后达到输出静默稳态，再允许自动投递首条提示词。 */
export async function waitForTerminalIdleSettle(
  tab: TerminalTab,
  options?: { minDelayMs?: number; quietMs?: number; maxWaitMs?: number; isCancelled?: () => boolean },
): Promise<boolean> {
  const minDelayMs = options?.minDelayMs ?? 320;
  const quietMs = options?.quietMs ?? 180;
  const maxWaitMs = options?.maxWaitMs ?? 1200;
  const isClosedOrCancelled = () => {
    const status = tab.status();
    return (
      !!options?.isCancelled?.() ||
      tab.disposed ||
      status === "exited" ||
      status === "error" ||
      !!tab.terminal.options.disableStdin
    );
  };
  if (isClosedOrCancelled()) return false;
  try {
    await tab.ready;
  } catch {
    return false;
  }
  const isStopped = () => isClosedOrCancelled() || tab.status() !== "running";
  if (isStopped()) return false;
  const start = Date.now();
  while (!isStopped()) {
    const now = Date.now();
    const elapsed = now - start;
    const quietFor = tab.lastOutputAt > 0 ? now - tab.lastOutputAt : elapsed;
    if (elapsed >= minDelayMs && (quietFor >= quietMs || elapsed >= maxWaitMs)) {
      return true;
    }
    await new Promise<void>((resolve) => window.setTimeout(resolve, 40));
  }
  return false;
}
function activeThreadTerminalTab(threadId: string): TerminalTab | undefined {
  const group = getTerminalGroup(`thread:${threadId}`);
  return group.peekTabs().find((tab) => !tab.disposed && untrack(tab.status) !== "exited" && untrack(tab.status) !== "error");
}

/** Rebind the viewer only. No init command is eligible on this path. */
export function retryMirroredTerminal(tab: TerminalTab) {
  if (!tab.mirror || tab.disposed || !tab.target || tab.target !== hostWindowTarget()) return;
  tab.allowInitialAutoSend = false;
  tab.needsReattachOnVisible = false;
  tab.ready = undefined;
  tab.viewerId = undefined;
  tab.setError("");
  tab.setCliReady(false);
  tab.setStatus("starting");
  tab.terminal.options.disableStdin = false;
  void ensureTerminalTabStarted(tab, { resetOnFirstChunk: true }).catch(() => {});
  tab.setMirrorState(null);
}

/** 确保指定终端会话已创建标签并启动底层 PTY（未挂载 DOM 时以 104×30 headless 启动；已启动则复用）。 */
export function ensureThreadTerminalStarted(
  threadId: string,
  cwd: string,
  options?: CreateTerminalTabOptions,
): TerminalTab | null {
  if (!threadId) return null;
  const group = getTerminalGroup(`thread:${threadId}`);
  let tab = group.peekTabs().find((item) => !item.disposed);
  if (!tab) {
    try {
      tab = createTerminalTab(group, threadId, cwd, { allowResume: true, ...options });
    } catch {
      return null;
    }
  }
  if (!tab.disposed && !tab.ready) {
    void ensureTerminalTabStarted(tab).catch(() => {});
  }
  return tab;
}

/** 启动终端 tab 背后的 PTY（若尚未启动）；允许在未挂载 DOM 时提前 headless 启动。 */
export function ensureTerminalTabStarted(
  tab: TerminalTab,
  opts?: { resetOnFirstChunk?: boolean },
): Promise<void> {
  if (tab.ready) return tab.ready;
  if (!tab.attached && !tab.opened) {
    // 未挂载 DOM 提前 headless 启动时，使用与画中画一致的干净桌面尺寸（104×30），
    // 避免以 xterm 默认 80×24 启动导致 TUI 排版过窄或后续展开画中画时画面不对齐。
    if (tab.terminal.cols !== PIP_DEFAULT_COLS || tab.terminal.rows !== PIP_DEFAULT_ROWS) {
      tab.terminal.resize(PIP_DEFAULT_COLS, PIP_DEFAULT_ROWS);
    }
  }
  const channel = new Channel<TerminalEvent>();
  tab.bindTerminalChannel(channel, {
    resetOnFirstChunk: opts?.resetOnFirstChunk ?? (tab.mirror && (tab.attachedExisting || tab.hasStarted)),
  });
  const gen = tab.attachGen;
  tab.ready = tab.startPty(channel).catch((error) => {
    if (!tab.disposed && gen === tab.attachGen) {
      tab.allowInitialAutoSend = false;
      tab.setCliReady(false);
      if (tab.mirror) {
        tab.setStatus("exited");
        tab.setMirrorState(error instanceof MirrorUnavailable ? error.reason : "offline");
      } else {
        tab.setError(String(error));
        tab.setStatus("error");
      }
      tab.terminal.options.disableStdin = true;
    }
    throw error;
  });
  void tab.ready.catch(() => {});
  return tab.ready;
}

function waitForAgyIdleOrTimeout(
  threadId: string,
  tab: TerminalTab,
  timeoutMs = 45_000,
): { promise: Promise<boolean>; cancel: (ok?: boolean) => void } {
  if (tab.cliReady && untrack(tab.cliReady)) {
    return {
      promise: Promise.resolve(tab.status() === "running" && !tab.disposed),
      cancel: () => {},
    };
  }
  let cancel: (ok?: boolean) => void = () => {};
  const promise = new Promise<boolean>((resolve) => {
    let settled = false;
    let disposeFn: (() => void) | undefined;
    const finish = (ok: boolean) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      clearInterval(statusPoll);
      disposeFn?.();
      resolve(ok);
    };
    cancel = (ok = true) => finish(ok);
    const timer = window.setTimeout(
      () => finish(tab.status() === "running" && !tab.disposed && tab.cliKind !== "codex"),
      timeoutMs,
    );
    const statusPoll = window.setInterval(() => {
      const status = tab.status();
      if (tab.disposed || status === "exited" || status === "error") finish(false);
      else if (tab.cliReady && untrack(tab.cliReady)) finish(true);
    }, 100);
    void listen<{ threadId: string; sessionId: string; state: string }>("terminal:agy-state", (event) => {
      if (event.payload.threadId !== threadId) return;
      // 动态读 tab.id：复用的 PTY 会把它从临时 UUID 改成目标机的真实 sessionId。
      if (event.payload.sessionId !== tab.id) return;
      if (event.payload.state === "idle") {
        tab.setCliReady?.(true);
        finish(true);
      } else if (event.payload.state === "error") {
        finish(false);
      }
    })
      .then((unlisten) => {
        if (settled) unlisten();
        else disposeFn = unlisten;
      })
      .catch(() => finish(false));
  });
  return { promise, cancel };
}

/** 远程向受管 CLI 终端会话发送提示词（未启动 PTY 时先在后台无界面拉起并等待空闲）。 */
export async function dispatchRemoteTerminalSend(
  threadId: string,
  cwd: string,
  payload: string,
  fontSize?: number,
  attachments?: { text: string; nativeImagePaths: string[]; fallbackPaths: string[] },
): Promise<void> {
  const safeCwd = typeof cwd === "string" ? cwd : "";
  const group = getTerminalGroup(`thread:${threadId}`);
  let tab = activeThreadTerminalTab(threadId);
  const spawnedHere = !tab;
  let idlePromise: Promise<boolean> | undefined;
  let cancelIdleWait: ((ok?: boolean) => void) | undefined;
  if (!tab) {
    // 若先前远程中止蜂群或进程异常退出留下了 exited/error 旧标签，先清理它，
    // 避免 WorkspaceTerminal（默认挂载 group.tabs()[0]）一直停留在旧的已退出标签上。
    const staleTabs = group
      .peekTabs()
      .filter((item) => !item.disposed && (untrack(item.status) === "exited" || untrack(item.status) === "error"));
    for (const stale of staleTabs) {
      await closeTerminalTab(group, stale).catch(() => {});
    }
    tab = createTerminalTab(group, threadId, safeCwd, { allowResume: true, fontSize });
    const idle = waitForAgyIdleOrTimeout(threadId, tab, 45_000);
    idlePromise = idle.promise;
    cancelIdleWait = idle.cancel;
  }
  await ensureTerminalTabStarted(tab);
  if (tab.disposed || tab.status() !== "running") {
    throw new Error(tab.error() || "CLI 终端启动失败");
  }
  if (!spawnedHere && tab.cliKind === "codex" && tab.cliReady && !untrack(tab.cliReady)) {
    const idle = waitForAgyIdleOrTimeout(threadId, tab, 45_000);
    idlePromise = idle.promise;
    cancelIdleWait = idle.cancel;
  }
  if (idlePromise) {
    if (tab.attachedExisting) {
      // 复用的 PTY 可能早已发过启动空闲事件，直接查当前态，不死等 45s。
      try {
        const live = await api.getTerminalCliState(threadId, tab.id);
        const ready = !!live && (!!live.phase || live.coordinatorBusy || (live.taskCount ?? 0) > 0);
        // 短路前先清掉 45s 定时器、100ms 轮询与 terminal:agy-state 监听。
        if (ready) {
          tab.setCliReady?.(true);
          cancelIdleWait?.();
        }
      } catch {
        // 查不到就继续等启动空闲事件
      }
    }
    const idleReady = await idlePromise;
    if (!idleReady) {
      throw new Error(tab.error() || "终端 CLI 尚未就绪");
    }
    const settled = await waitForTerminalIdleSettle(tab, {
      minDelayMs: 320,
      quietMs: 180,
      maxWaitMs: 1200,
    });
    if (!settled) {
      throw new Error("终端 CLI 初始化中断");
    }
  }
  const nativeImagePaths =
    tab.cliKind !== "devin" ? (attachments?.nativeImagePaths ?? []) : [];
  const extraFallbackPaths = attachments?.fallbackPaths ?? [];
  const baseText = attachments ? attachments.text : payload;
  const isClearCmd = nativeImagePaths.length === 0 && extraFallbackPaths.length === 0 && /^\/clear(?:\s|$)/i.test(payload.trim());
  const isPromptTurn =
    nativeImagePaths.length > 0 || extraFallbackPaths.length > 0 || !isAgySlashUiCommand(payload);
  let preparedBrief: Awaited<ReturnType<typeof prepareTerminalPromptWithDelegateBrief>> | null = null;
  let resolvedBaseText = baseText;
  let ok = false;
  try {
    if (nativeImagePaths.length > 0) {
      const targetTab = tab;
      ok = await sendTerminalInput(targetTab, "", {
        submit: true,
        useTerminalPaste: false,
        beforeText: async () => {
          let pastedPaths: string[] = [];
          let failedPaths: string[] = nativeImagePaths;
          if (api.pasteAgyTerminalImages) {
            try {
              const res = await api.pasteAgyTerminalImages(targetTab.id, nativeImagePaths);
              pastedPaths = res.pastedPaths ?? [];
              failedPaths = res.fallbackPaths ?? [];
            } catch {
              pastedPaths = [];
              failedPaths = nativeImagePaths;
            }
          }
          if (pastedPaths.length > 0) {
            await new Promise<void>((resolve) => window.setTimeout(resolve, 120));
          }
          const resolvedText = formatAgyPromptAfterImagePaste(
            baseText,
            pastedPaths.length,
            [...failedPaths, ...extraFallbackPaths],
            true,
          );
          resolvedBaseText = resolvedText;
          if (isPromptTurn && resolvedText) {
            preparedBrief = await prepareTerminalPromptWithDelegateBrief(threadId, resolvedText);
            return preparedBrief.payload;
          }
          return resolvedText;
        },
      });
    } else {
      let outboundPayload = payload;
      if (isPromptTurn && tab.cliKind !== "devin") {
        preparedBrief = await prepareTerminalPromptWithDelegateBrief(threadId, payload);
        outboundPayload = preparedBrief.payload;
      }
      ok = await sendTerminalInput(tab, outboundPayload);
    }
  } catch (err) {
    preparedBrief?.rollback();
    throw err;
  }
  if (!ok) {
    preparedBrief?.rollback();
    throw new Error(tab.error() || "终端未就绪，发送失败");
  }
  preparedBrief?.commit();
  if (preparedBrief?.injected) {
    const userTyped = promptDisplayOf(baseText) ?? promptDisplayOf(resolvedBaseText) ?? resolvedBaseText;
    rememberPromptDisplay(preparedBrief.payload, userTyped);
  }
  if (isClearCmd && tab.cliKind !== "devin") {
    resetBriefSentRevision(threadId);
  }
}

/** 远程停止 CLI 当前轮次（反重力多题 ask_question 按题数逐题发 Esc；Devin 按两次 Esc）。 */
export async function dispatchRemoteTerminalCancel(threadId: string): Promise<boolean> {
  const tab = activeThreadTerminalTab(threadId);
  if (!tab) return false;
  if (tab.cliKind === "devin") {
    return await sendTerminalKeySteps(tab, buildDevinCancelSteps());
  }
  if (tab.cliKind === "antigravity") {
    try {
      const turns: AgyTurn[] = await api.getAgyTerminalTurns(threadId);
      const pendingAsk = findActivePendingAgyAsk(turns);
      if (pendingAsk && pendingAsk.questions.length > 1) {
        return await sendTerminalKeySteps(tab, buildAgyAskSkipSteps(pendingAsk.questions.length));
      }
    } catch {
      // 回退单次 Esc
    }
  }
  return sendTerminalCancel(tab);
}

/** 远程提交或跳过反重力 / Codex CLI 的交互提问卡片。 */
export async function dispatchRemoteTerminalAsk(
  threadId: string,
  askId: string,
  skip: boolean,
  submissions: AgyAskSubmissionItem[],
): Promise<boolean> {
  const tab = activeThreadTerminalTab(threadId);
  if (!tab) return false;
  if (tab.cliKind === "codex") {
    try {
      if (skip) {
        await api.skipCodexTerminalAsk(threadId, askId);
      } else {
        await api.submitCodexTerminalAsk(threadId, askId, submissions);
      }
      return true;
    } catch {
      return false;
    }
  }
  const turns: AgyTurn[] = await api.getAgyTerminalTurns(threadId);
  const pendingAsk = findActivePendingAgyAsk(turns);
  const expectedId = askId.trim();
  if (!pendingAsk || (expectedId && pendingAsk.id !== expectedId)) return false;
  const steps = skip
    ? buildAgyAskSkipSteps(pendingAsk.questions.length)
    : buildAgyAskKeySteps(pendingAsk.questions, submissions);
  if (steps.length === 0) return false;
  return await sendTerminalKeySteps(tab, steps);
}

export const TERMINAL_RECLAIM_INTERVAL_MS = 60_000;
export const TERMINAL_DETACH_GRACE_MS = 30_000;
export const TERMINAL_EXITED_IDLE_TTL_MS = 60_000;
export const TERMINAL_CLI_IDLE_TTL_MS = 10 * 60_000;
export const TERMINAL_SHELL_IDLE_TTL_MS = 20 * 60_000;
export const TERMINAL_MAX_IDLE_CLI = 4;
export const TERMINAL_MAX_IDLE_TOTAL = 6;

export type TerminalReclaimCandidate = {
  id: string;
  threadId: string | null;
  status: "starting" | "running" | "exited" | "error";
  attached: boolean;
  cliKind: TerminalCliKind | null;
  lastActiveAt: number;
  detachedAt: number;
  guarded: boolean;
  checkedShellChildren: boolean;
  backend?: TerminalRuntimeSnapshotItem | null;
};

export type TerminalReclaimPolicy = {
  now?: number;
  detachGraceMs?: number;
  exitedIdleTtlMs?: number;
  cliIdleTtlMs?: number;
  shellIdleTtlMs?: number;
  maxIdleCli?: number;
  maxIdleTotal?: number;
};

/**
 * 纯策略：从当前所有终端标签中选出可安全自动回收（空闲 TTL 或超出 LRU 保活上限）的 ID 列表。
 * 保证前台可见、正在运行、存在后台任务/排队消息、或普通 Shell 下仍有运行中子进程的终端绝不被回收。
 */
export function selectTerminalsToReclaim(
  candidates: TerminalReclaimCandidate[],
  policy?: TerminalReclaimPolicy,
): string[] {
  const now = policy?.now ?? Date.now();
  const detachGraceMs = policy?.detachGraceMs ?? TERMINAL_DETACH_GRACE_MS;
  const exitedIdleTtlMs = policy?.exitedIdleTtlMs ?? TERMINAL_EXITED_IDLE_TTL_MS;
  const cliIdleTtlMs = policy?.cliIdleTtlMs ?? TERMINAL_CLI_IDLE_TTL_MS;
  const shellIdleTtlMs = policy?.shellIdleTtlMs ?? TERMINAL_SHELL_IDLE_TTL_MS;
  const maxIdleCli = policy?.maxIdleCli ?? TERMINAL_MAX_IDLE_CLI;
  const maxIdleTotal = policy?.maxIdleTotal ?? TERMINAL_MAX_IDLE_TOTAL;

  const toReclaim = new Set<string>();
  const survivingCli: TerminalReclaimCandidate[] = [];
  const survivingShell: TerminalReclaimCandidate[] = [];

  for (const item of candidates) {
    if (item.attached || item.guarded || item.status === "starting") continue;

    const detachedMs = Math.max(0, now - (item.detachedAt || item.lastActiveAt));
    if (item.status === "exited" || item.status === "error") {
      if (detachedMs >= exitedIdleTtlMs) {
        toReclaim.add(item.id);
      }
      continue;
    }

    const backend = item.backend;
    if (!backend || backend.running || backend.taskCount > 0 || (backend.subagentCount ?? 0) > 0) continue;

    const frontendIdleMs = Math.max(0, now - item.lastActiveAt);
    const effectiveIdleMs = Math.min(frontendIdleMs, Math.max(0, backend.idleMs));
    if (detachedMs < detachGraceMs || effectiveIdleMs < detachGraceMs) continue;

    const cliKind = item.cliKind ?? backend.cliKind ?? null;
    if (cliKind) {
      if (effectiveIdleMs >= cliIdleTtlMs) {
        toReclaim.add(item.id);
      } else if (backend.phase === "idle" || backend.phase === "error") {
        survivingCli.push(item);
      }
    } else {
      if (!item.checkedShellChildren || backend.hasChildProcess) continue;
      if (effectiveIdleMs >= shellIdleTtlMs) {
        toReclaim.add(item.id);
      } else {
        survivingShell.push(item);
      }
    }
  }

  // CLI 后台空闲热进程 LRU 上限淘汰（与 Antigravity ACP 进程池保活规模保持一致）
  survivingCli.sort((a, b) => a.lastActiveAt - b.lastActiveAt);
  while (survivingCli.length > maxIdleCli) {
    const victim = survivingCli.shift();
    if (victim) toReclaim.add(victim.id);
  }

  // 总后台空闲终端 LRU 上限淘汰：优先淘汰可无感 --resume 的 CLI 终端，再淘汰无子进程的普通 Shell
  survivingShell.sort((a, b) => a.lastActiveAt - b.lastActiveAt);
  let totalSurviving = survivingCli.length + survivingShell.length;
  while (totalSurviving > maxIdleTotal) {
    const victim = survivingCli.shift() ?? survivingShell.shift();
    if (!victim) break;
    toReclaim.add(victim.id);
    totalSurviving -= 1;
  }

  return [...toReclaim];
}

type TerminalReclaimGuard = (threadId: string) => boolean;
const reclaimGuards = new Set<TerminalReclaimGuard>();
let reclaimInFlight = false;
let reclaimDebounceTimer: ReturnType<typeof setTimeout> | undefined;
let reclaimIntervalTimer: ReturnType<typeof setInterval> | undefined;

export function registerTerminalReclaimGuard(guard: TerminalReclaimGuard): () => void {
  reclaimGuards.add(guard);
  return () => {
    reclaimGuards.delete(guard);
  };
}

function isThreadGuardedFromReclaim(threadId: string | null): boolean {
  if (!threadId) return false;
  for (const guard of reclaimGuards) {
    try {
      if (guard(threadId)) return true;
    } catch {
      return true;
    }
  }
  return false;
}

export function scheduleTerminalReclaim(delayMs = 5_000): void {
  if (typeof window === "undefined") return;
  if (reclaimDebounceTimer !== undefined) clearTimeout(reclaimDebounceTimer);
  reclaimDebounceTimer = setTimeout(() => {
    reclaimDebounceTimer = undefined;
    void reclaimIdleTerminals();
  }, Math.max(250, delayMs));
}

export async function reclaimIdleTerminals(policy?: TerminalReclaimPolicy): Promise<string[]> {
  if (reclaimInFlight) return [];
  reclaimInFlight = true;
  try {
    const now = policy?.now ?? Date.now();
    const detachGraceMs = policy?.detachGraceMs ?? TERMINAL_DETACH_GRACE_MS;
    const shellIdleTtlMs = policy?.shellIdleTtlMs ?? TERMINAL_SHELL_IDLE_TTL_MS;
    const maxIdleTotal = policy?.maxIdleTotal ?? TERMINAL_MAX_IDLE_TOTAL;

    const entries: Array<{ group: TerminalGroup; tab: TerminalTab; status: "starting" | "running" | "exited" | "error" }> = [];
    let detachedRunningCount = 0;
    for (const group of groups.values()) {
      for (const tab of [...group.peekTabs()]) {
        if (tab.disposed) continue;
        const status = untrack(tab.status);
        entries.push({ group, tab, status });
        if (!tab.attached && status === "running") {
          detachedRunningCount += 1;
        }
      }
    }
    if (entries.length === 0) return [];

    const hasDetachedRunning = detachedRunningCount > 0;
    const checkShellChildren: string[] = [];
    if (hasDetachedRunning) {
      for (const { tab, status } of entries) {
        if (tab.attached || status !== "running" || tab.cliKind !== null) continue;
        if (isThreadGuardedFromReclaim(tab.threadId)) continue;
        const detachedMs = Math.max(0, now - (tab.detachedAt || tab.lastActiveAt));
        const idleMs = Math.max(0, now - tab.lastActiveAt);
        if (
          detachedMs >= detachGraceMs &&
          (idleMs >= shellIdleTtlMs || detachedRunningCount > maxIdleTotal)
        ) {
          checkShellChildren.push(tab.id);
        }
      }
    }
    const checkedShellSet = new Set(checkShellChildren);

    let backendMap: Map<string, TerminalRuntimeSnapshotItem> | null = null;
    if (hasDetachedRunning) {
      try {
        const snapshot = await terminalApi.snapshot(checkShellChildren);
        if (Array.isArray(snapshot)) {
          backendMap = new Map(snapshot.map((item) => [item.id, item]));
        }
      } catch {
        // 无法获取后端运行态（如测试 mock 环境）时，仅允许回收前端已明确退出的旧标签，绝不误杀运行中终端。
        backendMap = null;
      }
    }

    const candidates: TerminalReclaimCandidate[] = entries.map(({ tab, status }) => ({
      id: tab.id,
      threadId: tab.threadId,
      status,
      attached: tab.attached || tab.host.isConnected,
      cliKind: tab.cliKind,
      lastActiveAt: tab.lastActiveAt,
      detachedAt: tab.detachedAt,
      guarded: isThreadGuardedFromReclaim(tab.threadId),
      checkedShellChildren: checkedShellSet.has(tab.id),
      backend: backendMap?.get(tab.id) ?? null,
    }));

    const victimIds = selectTerminalsToReclaim(candidates, { ...policy, now });
    if (victimIds.length === 0) return [];

    const victimSet = new Set(victimIds);
    const closed: string[] = [];
    for (const { group, tab } of entries) {
      if (!victimSet.has(tab.id) || tab.disposed || tab.attached || tab.host.isConnected) continue;
      if (isThreadGuardedFromReclaim(tab.threadId)) continue;
      try {
        await closeTerminalTab(group, tab, {
          detachOnly: isStarlinkActive() || tab.attachedExisting,
        });
        closed.push(tab.id);
      } catch {
        // 忽略并发已关闭错误
      }
    }
    return closed;
  } finally {
    reclaimInFlight = false;
  }
}

function findTerminalTabById(sessionId: string): TerminalTab | undefined {
  for (const group of groups.values()) {
    for (const tab of group.peekTabs()) {
      if (tab.id === sessionId) return tab;
    }
  }
  return undefined;
}

/** Starlink 断线重连后把运行中的标签重新挂回目标机 PTY，并回放历史输出与 CLI 实时阶段。 */
function reattachRunningTerminals(): Promise<void> {
  const tasks: Promise<unknown>[] = [];
  for (const group of groups.values()) {
    for (const tab of group.peekTabs()) {
      if (tab.disposed || !tab.ready) continue;
      if (tab.mirror) {
        if (!untrack(tab.mirrorState) || tab.attached || isThreadGuardedFromReclaim(tab.threadId)) {
          retryMirroredTerminal(tab);
          const nextReady = (tab as { ready?: Promise<void> }).ready;
          if (nextReady) {
            const targetTab = tab;
            tasks.push(
              nextReady
                .then(() => {
                  if (targetTab.threadId && targetTab.cliKind && !targetTab.disposed && untrack(targetTab.status) === "running") {
                    return syncInitialCliReady(targetTab.threadId, targetTab, { forceQuery: true });
                  }
                })
                .catch(() => {}),
            );
          }
        }
        continue;
      }
      if (untrack(tab.status) !== "running") continue;
      if (tab.cliKind) tab.setCliReady(false);
      const channel = new Channel<TerminalEvent>();
      tab.bindTerminalChannel(channel, { resetOnFirstChunk: true });
      // 连续两次重连时，旧请求的回调不能影响已由新 channel 接手的标签。
      const gen = tab.attachGen;
      const attachTask = terminalApi
        .attach(tab.id, channel)
        .then((info) => {
          if (tab.disposed || gen !== tab.attachGen) return;
          tab.attachedExisting = true;
          tab.adoptSessionIdentity(info.sessionId);
          tab.viewerId = info.viewerId;
          tab.suppressAutoReplies = !info.primary;
          // 重连后 CLI 早已启动，绝不能再注入 initCommand。
          tab.initSent = true;
          tab.effectiveInitCommand = "";
          if (info.cliKind === "antigravity" || info.cliKind === "devin" || info.cliKind === "codex") {
            tab.cliKind = info.cliKind;
          }
          if (info.altScreen && !tab.altScreen) tab.setAltScreen(true);
          tab.syncReattachedSize(info.cols, info.rows);
          tab.requestReuseRedraw();
          if (tab.threadId && tab.cliKind) {
            return syncInitialCliReady(tab.threadId, tab, { forceQuery: true });
          }
        })
        .catch((error) => {
          if (tab.disposed || gen !== tab.attachGen) return;
          // 瞬态错误（重连中/超时）只保留 running，等下一次重连；只有后端明确说会话没了才判 exited。
          if (!isTerminalGoneError(error)) {
            if (tab.threadId && tab.cliKind) {
              return syncInitialCliReady(tab.threadId, tab, { forceQuery: true });
            }
            return;
          }
          tab.setCliReady(false);
          tab.setStatus("exited");
          tab.terminal.options.disableStdin = true;
          tab.terminal.write("\r\n[进程已退出]\r\n");
          if (tab.threadId) clearTerminalCliPhase(tab.threadId);
        });
      tasks.push(attachTask);
    }
  }
  const combined = tasks.length > 0 ? Promise.allSettled(tasks).then(() => {}) : Promise.resolve();
  if (tasks.length > 0) holdStarlinkResumeSync(combined);
  return combined;
}

/** 只有后端明确表示会话不存在/已关闭/已退出时，才把标签永久标成 exited。 */
function isTerminalGoneError(error: unknown): boolean {
  const text = String((error as { message?: string } | undefined)?.message ?? error ?? "");
  return /终端已关闭|终端已退出/.test(text);
}

const settlingCliReadyIds = new Set<string>();

function markTabCliReadyAfterIdleSettle(tab: TerminalTab): void {
  if (tab.disposed || untrack(tab.cliReady) || settlingCliReadyIds.has(tab.id)) return;
  const sessionId = tab.id;
  settlingCliReadyIds.add(sessionId);
  void waitForTerminalIdleSettle(tab, {
    minDelayMs: 320,
    quietMs: 180,
    maxWaitMs: 1200,
  })
    .then((settled) => {
      if (settled && !tab.disposed && untrack(tab.status) === "running") {
        tab.setCliReady(true);
      }
    })
    .finally(() => {
      settlingCliReadyIds.delete(sessionId);
    });
}

function syncInitialCliReady(
  threadId: string,
  tab: TerminalTab,
  options?: { forceQuery?: boolean },
): Promise<void> {
  if (
    !tab.cliKind ||
    tab.disposed ||
    (!options?.forceQuery && untrack(tab.cliReady)) ||
    typeof api.getTerminalCliState !== "function"
  ) {
    return Promise.resolve();
  }
  const gen = tab.attachGen;
  return api.getTerminalCliState(threadId, tab.id)
    .then((live) => {
      if (!live || tab.disposed || gen !== tab.attachGen) return;
      const phase = live.phase;
      // 必须先写入跨视图 CLI 运行态，再放开 cliReady；否则未挂载视图的队列会在工作态立刻抢发下一条。
      setTerminalCliPhase(threadId, phase);
      if (untrack(tab.cliReady)) return;
      if (isRunningTerminalCliPhase(phase)) {
        tab.setCliReady(true);
      } else if (phase === "idle") {
        markTabCliReadyAfterIdleSettle(tab);
      }
    })
    .catch(() => {});
}

function syncTerminalsOnForegroundResume(): Promise<void> {
  if (!isStarlinkActive()) return Promise.resolve();
  const tasks: Promise<unknown>[] = [];
  for (const group of groups.values()) {
    for (const tab of group.peekTabs()) {
      if (tab.disposed || !tab.ready) continue;
      if (
        tab.mirror &&
        (tab.attached || isThreadGuardedFromReclaim(tab.threadId)) &&
        (tab.needsReattachOnVisible || untrack(tab.mirrorState) === "offline")
      ) {
        retryMirroredTerminal(tab);
        const nextReady = (tab as { ready?: Promise<void> }).ready;
        if (nextReady) {
          const targetTab = tab;
          tasks.push(
            nextReady
              .then(() => {
                if (targetTab.threadId && targetTab.cliKind && !targetTab.disposed && untrack(targetTab.status) === "running") {
                  return syncInitialCliReady(targetTab.threadId, targetTab, { forceQuery: true });
                }
              })
              .catch(() => {}),
          );
        }
      } else if (tab.cliKind && tab.threadId && untrack(tab.status) === "running") {
        tasks.push(syncInitialCliReady(tab.threadId, tab, { forceQuery: true }));
      }
    }
  }
  const combined = tasks.length > 0 ? Promise.allSettled(tasks).then(() => {}) : Promise.resolve();
  if (tasks.length > 0) holdStarlinkResumeSync(combined);
  return combined;
}

if (typeof window !== "undefined") {
  try {
    // A slow desktop launch can finish after the bounded snapshot probes.
    // Treat this event only as a hint. Re-read the current Host and attach
    // by exact thread/kind, never by an event-supplied process ID.
    void listen<string>("terminal:available", ({ payload: threadId }) => {
      const group = groups.get(`thread:${threadId}`);
      if (!group) return;
      for (const tab of untrack(group.tabs)) {
        if (!tab.mirror || tab.disposed || tab.threadId !== threadId || !tab.ready ||
            (!tab.attached && !isThreadGuardedFromReclaim(threadId))) continue;
        const ready = tab.ready;
        const retry = () => {
          if (tab.ready === ready && untrack(tab.mirrorState) === "missing") retryMirroredTerminal(tab);
        };
        void ready.then(retry, retry);
      }
    }).catch(() => {});
    void listen<{ threadId: string; sessionId: string; state: string }>("terminal:agy-state", (event) => {
      const tab = findTerminalTabById(event.payload.sessionId);
      if (!tab || tab.disposed) return;
      const phase = event.payload.state;
      // 持续把所有受管 CLI 的实时阶段同步到全局信号，即使视图未挂载或 cliReady 已置位。
      setTerminalCliPhase(event.payload.threadId || tab.threadId, phase);
      if (untrack(tab.cliReady)) return;
      if (isRunningTerminalCliPhase(phase)) {
        tab.setCliReady(true);
        return;
      }
      if (phase === "idle") {
        markTabCliReadyAfterIdleSettle(tab);
      }
    }).catch(() => {});
  } catch {
    // 非 Tauri 测试环境无事件监听桥接时忽略
  }
  reclaimIntervalTimer = setInterval(() => {
    void reclaimIdleTerminals();
  }, TERMINAL_RECLAIM_INTERVAL_MS);
  try {
    onStarlinkReconnected(reattachRunningTerminals);
    onStarlinkForegroundResumed(syncTerminalsOnForegroundResume);
  } catch {
    // 非 Starlink 环境忽略
  }
  let terminalPageHidden = false;
  const resumeMirroredTerminalsOnForeground = () => {
    if (!terminalPageHidden) return;
    terminalPageHidden = false;
    // Web Starlink 由 webClient 探活确认后通过 onStarlinkForegroundResumed / onStarlinkReconnected 统一恢复，
    // 避免刚切回前台就向可能半开的旧 WebSocket 发 attach RPC。
    if (!isStarlinkActive() || isWebStarlinkMode()) return;
    void syncTerminalsOnForegroundResume();
  };
  if (typeof document !== "undefined") {
    document.addEventListener("visibilitychange", () => {
      if (document.visibilityState === "hidden") {
        terminalPageHidden = true;
      } else if (document.visibilityState === "visible") {
        resumeMirroredTerminalsOnForeground();
      }
    });
  }
  window.addEventListener("pageshow", (event) => {
    if ((event as PageTransitionEvent).persisted || terminalPageHidden) {
      resumeMirroredTerminalsOnForeground();
    }
  });
  window.addEventListener("pagehide", (event) => {
    terminalPageHidden = true;
    // 移动端切后台或 bfcache 挂起会触发 pagehide；Web Starlink 下真实关闭页面由 Host 的
    // drop_client 自动解绑频道，不能在此销毁终端标签与回收定时器，否则切回前台后终端永久失联。
    if (event.persisted || !isTauriRuntime()) return;
    if (reclaimDebounceTimer !== undefined) {
      clearTimeout(reclaimDebounceTimer);
      reclaimDebounceTimer = undefined;
    }
    if (reclaimIntervalTimer !== undefined) {
      clearInterval(reclaimIntervalTimer);
      reclaimIntervalTimer = undefined;
    }
    // 切入/退出 Starlink 的重载：本机旧视图由 Rust 侧解绑、目标机侧由 drop_client 解绑，
    // 此时再发 close/detach 会打到错误的一端。
    if (isStarlinkReloading()) return;
    for (const group of groups.values())
      for (const tab of [...group.peekTabs()])
        void closeTerminalTab(group, tab, {
          // 关窗/重载/断开 Starlink 都不得杀掉目标机正在展示的 CLI。
          detachOnly: isStarlinkActive() || tab.attachedExisting,
        }).catch(() => {});
  });
}
