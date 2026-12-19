import { isMobileViewport } from "../responsive";
import { createEffect, createMemo, createSignal, onCleanup, onSettled, Show, untrack } from "solid-js";
import { createTerminalTab, ensureTerminalTabStarted, getTerminalGroup, type TerminalCliKind } from "../terminalSessions";
import WorkspaceTerminal, { type TerminalAgentTone } from "./WorkspaceTerminal";
import { IconTerminal } from "./icons";
import "./TerminalPipOverlay.css";

export type TerminalPipMode = "pip" | "expanded" | "minimized";
export interface ThreadPipState {
  mode: TerminalPipMode;
  restoreMode: "pip" | "expanded";
}
type PipCorner = "br" | "tr" | "bl" | "tl";

const PIP_CORNER_KEY = "nova:cli-pip-corner";
const PIP_SIZE_KEY = "nova:cli-pip-size";
const PIP_THREAD_STATES_KEY = "nova:cli-pip-thread-states";
const PIP_DEFAULT_MODE_KEY = "nova:cli-pip-default-mode";
const MAX_SAVED_PIP_THREADS = 200;

function isValidPipMode(v: unknown): v is TerminalPipMode {
  return v === "pip" || v === "expanded" || v === "minimized";
}

function isValidRestoreMode(v: unknown): v is "pip" | "expanded" {
  return v === "pip" || v === "expanded";
}

const pipThreadStates = new Map<string, ThreadPipState>();
let pipDefaultMode: "pip" | "minimized" = "pip";
let pipStatesHydrated = false;

function ensurePipStatesHydrated(): void {
  if (pipStatesHydrated) return;
  pipStatesHydrated = true;
  try {
    const savedDefault = localStorage.getItem(PIP_DEFAULT_MODE_KEY);
    if (savedDefault === "minimized" || savedDefault === "pip") {
      pipDefaultMode = savedDefault;
    }
    const raw = JSON.parse(localStorage.getItem(PIP_THREAD_STATES_KEY) ?? "null") as
      | Record<string, { mode?: unknown; restoreMode?: unknown }>
      | null;
    if (raw && typeof raw === "object") {
      for (const [id, entry] of Object.entries(raw)) {
        if (!id || !entry || typeof entry !== "object") continue;
        if (!isValidPipMode(entry.mode)) continue;
        const restoreMode: "pip" | "expanded" = isValidRestoreMode(entry.restoreMode)
          ? entry.restoreMode
          : entry.mode === "expanded"
            ? "expanded"
            : "pip";
        pipThreadStates.set(id, { mode: entry.mode, restoreMode });
      }
    }
  } catch { /* ignore storage errors */ }
}

function persistPipStates(): void {
  try {
    localStorage.setItem(PIP_DEFAULT_MODE_KEY, pipDefaultMode);
    const out: Record<string, ThreadPipState> = {};
    for (const [id, st] of pipThreadStates) {
      out[id] = st;
    }
    localStorage.setItem(PIP_THREAD_STATES_KEY, JSON.stringify(out));
  } catch { /* ignore storage errors */ }
}

export function loadThreadPipState(threadId: string): ThreadPipState {
  ensurePipStatesHydrated();
  const saved = threadId ? pipThreadStates.get(threadId) : undefined;
  if (saved) return { ...saved };
  return { mode: pipDefaultMode, restoreMode: "pip" };
}

export function saveThreadPipState(
  threadId: string,
  mode: TerminalPipMode,
  restoreMode: "pip" | "expanded",
): void {
  ensurePipStatesHydrated();
  if (threadId) {
    pipThreadStates.delete(threadId);
    pipThreadStates.set(threadId, { mode, restoreMode });
    while (pipThreadStates.size > MAX_SAVED_PIP_THREADS) {
      const oldest = pipThreadStates.keys().next().value;
      if (oldest === undefined) break;
      pipThreadStates.delete(oldest);
    }
  }
  pipDefaultMode = mode === "minimized" ? "minimized" : "pip";
  persistPipStates();
}
const LOGICAL_STAGE_W = 880;
const LOGICAL_STAGE_H = 544;
const PIP_HEAD_H = 29;
const PIP_MARGIN = 14;
const MIN_PIP_W = 264;
const MAX_PIP_W = 500;
const DEFAULT_PIP_W = 340;
const DEFAULT_PIP_H = 216;

function loadPipCorner(): PipCorner {
  try {
    const saved = localStorage.getItem(PIP_CORNER_KEY);
    if (saved === "br" || saved === "tr" || saved === "bl" || saved === "tl") return saved;
  } catch { /* ignore */ }
  return "br";
}

function loadPipSize(): { w: number; h: number } {
  try {
    const raw = JSON.parse(localStorage.getItem(PIP_SIZE_KEY) ?? "null") as { w?: number; h?: number } | null;
    if (raw && typeof raw.w === "number" && typeof raw.h === "number") {
      return {
        w: Math.max(MIN_PIP_W, Math.min(MAX_PIP_W, Math.round(raw.w))),
        h: Math.max(168, Math.min(340, Math.round(raw.h))),
      };
    }
  } catch { /* ignore */ }
  return { w: DEFAULT_PIP_W, h: DEFAULT_PIP_H };
}

function IconExpand(props: { size?: number }) {
  const s = () => props.size ?? 13;
  return (
    <svg width={s()} height={s()} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
      <path d="M9.5 2.5h4v4M6.5 13.5h-4v-4M13.5 2.5l-4.5 4.5M2.5 13.5l4.5-4.5" />
    </svg>
  );
}

function IconCollapsePip(props: { size?: number }) {
  const s = () => props.size ?? 13;
  return (
    <svg width={s()} height={s()} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
      <rect x="2" y="2.5" width="12" height="11" rx="2" />
      <rect x="7.5" y="7.5" width="5" height="4" rx="0.8" fill="currentColor" stroke="none" />
    </svg>
  );
}

function IconMinimize(props: { size?: number }) {
  const s = () => props.size ?? 13;
  return (
    <svg width={s()} height={s()} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" aria-hidden="true">
      <path d="M3.5 8h9" />
    </svg>
  );
}

export function TerminalPipOverlay(props: {
  threadId: string;
  mode: TerminalPipMode;
  restoreMode?: "pip" | "expanded";
  onModeChange: (mode: TerminalPipMode) => void;
  cliLabel: string;
  cliKind?: TerminalCliKind | null;
  cwd: string;
  initCommand?: string;
  altScreen?: boolean;
  statusSummary?: string;
  agentStateLabel?: string;
  agentStateTone?: TerminalAgentTone;
  attention?: boolean;
  focused?: boolean;
  fontSize?: number;
  hostEl: () => HTMLElement | undefined;
  onTerminalBodyRef?: (el: HTMLDivElement | undefined) => void;
}) {
  const [corner, setCorner] = createSignal<PipCorner>(loadPipCorner());
  const [pipSize, setPipSize] = createSignal(loadPipSize());
  const [dragPos, setDragPos] = createSignal<{ x: number; y: number } | null>(null);
  const [hostWidth, setHostWidth] = createSignal(900);
  const [hostHeight, setHostHeight] = createSignal(640);

  let stopDrag: (() => void) | undefined;
  onCleanup(() => {
    stopDrag?.();
    props.onTerminalBodyRef?.(undefined);
  });

  // 监测宿主窗格尺寸：约束画中画不溢出所属分屏窗格。
  onSettled(() => {
    const syncHost = () => {
      const el = props.hostEl();
      if (!el) return;
      if (el.clientWidth > 0) setHostWidth(el.clientWidth);
      if (el.clientHeight > 0) setHostHeight(el.clientHeight);
    };
    syncHost();
    const el = props.hostEl();
    if (!el) return;
    const ro = new ResizeObserver(syncHost);
    ro.observe(el);
    return () => ro.disconnect();
  });

  // 即使在最小化态进入，也确保底层 PTY 启动，不依赖是否展开画中画。
  createEffect(
    () => [props.threadId, props.mode] as const,
    ([tid, mode]) => {
      if (mode !== "minimized" || !tid) return;
      const group = getTerminalGroup(`thread:${tid}`);
      untrack(() => {
        if (group.tabs().length === 0) {
          try {
            const tab = createTerminalTab(group, tid, props.cwd, {
              initCommand: props.initCommand,
              expectedCli: props.cliKind,
              fontSize: props.fontSize,
              altScreen: props.altScreen,
              allowResume: true,
            });
            void ensureTerminalTabStarted(tab).catch(() => {});
          } catch { /* error displayed when opened */ }
        }
      });
    },
  );

  // 最小化态不挂载 WorkspaceTerminal / TerminalSurface，需兜底 headless 启动尚未启动的 tab
  //（例如最小化态触发「恢复会话 / 停止蜂群」后重建的新 tab），且不在 tabs 置空瞬间抢建以避免与 close 竞态。
  createEffect(
    () => {
      if (props.mode !== "minimized" || !props.threadId) return undefined;
      return getTerminalGroup(`thread:${props.threadId}`).tabs()[0];
    },
    (tab) => {
      if (!tab || tab.disposed || tab.ready) return;
      void ensureTerminalTabStarted(tab).catch(() => {});
    },
  );

  const effectiveSize = createMemo(() => {
    const maxW = Math.max(220, Math.min(MAX_PIP_W, hostWidth() - PIP_MARGIN * 2));
    const maxH = Math.max(150, Math.min(340, hostHeight() - PIP_MARGIN * 2));
    return {
      w: Math.min(pipSize().w, maxW),
      h: Math.min(pipSize().h, maxH),
    };
  });

  const pipScale = createMemo(() => {
    const innerW = Math.max(120, effectiveSize().w);
    const innerH = Math.max(90, effectiveSize().h - PIP_HEAD_H);
    return Math.min(innerW / LOGICAL_STAGE_W, innerH / LOGICAL_STAGE_H);
  });

  const cornerCoords = (c: PipCorner, w: number, h: number) => {
    const hw = hostWidth();
    const hh = hostHeight();
    const x = c === "bl" || c === "tl" ? PIP_MARGIN : Math.max(PIP_MARGIN, hw - w - PIP_MARGIN);
    const y = c === "tl" || c === "tr" ? PIP_MARGIN : Math.max(PIP_MARGIN, hh - h - PIP_MARGIN);
    return { x, y };
  };

  const cardStyle = createMemo(() => {
    const { w, h } = effectiveSize();
    const pos = dragPos() ?? cornerCoords(corner(), w, h);
    return {
      width: `${w}px`,
      height: `${h}px`,
      left: `${pos.x}px`,
      top: `${pos.y}px`,
    };
  });

  const startHeaderDrag = (e: PointerEvent) => {
    if (e.button !== 0) return;
    if ((e.target as HTMLElement | null)?.closest("button")) return;
    e.preventDefault();
    stopDrag?.();
    const { w, h } = effectiveSize();
    const origin = cornerCoords(corner(), w, h);
    const startX = e.clientX;
    const startY = e.clientY;
    let moved = false;
    let latest = origin;

    const onMove = (ev: PointerEvent) => {
      const dx = ev.clientX - startX;
      const dy = ev.clientY - startY;
      if (!moved && dx * dx + dy * dy < 16) return;
      moved = true;
      const nx = Math.max(PIP_MARGIN, Math.min(hostWidth() - w - PIP_MARGIN, origin.x + dx));
      const ny = Math.max(PIP_MARGIN, Math.min(hostHeight() - h - PIP_MARGIN, origin.y + dy));
      latest = { x: nx, y: ny };
      setDragPos(latest);
    };
    const cleanup = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
      stopDrag = undefined;
    };
    const onUp = () => {
      cleanup();
      if (moved) {
        const cx = latest.x + w / 2;
        const cy = latest.y + h / 2;
        const nextCorner: PipCorner =
          cy < hostHeight() / 2
            ? (cx < hostWidth() / 2 ? "tl" : "tr")
            : (cx < hostWidth() / 2 ? "bl" : "br");
        setCorner(nextCorner);
        try { localStorage.setItem(PIP_CORNER_KEY, nextCorner); } catch { /* ignore */ }
      }
      setDragPos(null);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
    stopDrag = cleanup;
  };

  const startCornerResize = (e: PointerEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    stopDrag?.();
    const c = corner();
    const startX = e.clientX;
    const startY = e.clientY;
    const startW = effectiveSize().w;
    const startH = effectiveSize().h;
    const signX = c === "br" || c === "tr" ? -1 : 1;
    const signY = c === "br" || c === "bl" ? -1 : 1;

    const onMove = (ev: PointerEvent) => {
      const nw = Math.max(MIN_PIP_W, Math.min(MAX_PIP_W, Math.round(startW + (ev.clientX - startX) * signX)));
      const nh = Math.max(168, Math.min(340, Math.round(startH + (ev.clientY - startY) * signY)));
      setPipSize({ w: nw, h: nh });
    };
    const cleanup = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
      stopDrag = undefined;
    };
    const onUp = () => {
      cleanup();
      try { localStorage.setItem(PIP_SIZE_KEY, JSON.stringify(untrack(pipSize))); } catch { /* ignore */ }
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
    stopDrag = cleanup;
  };

  const toneClass = () => (props.agentStateTone ? `tone-${props.agentStateTone}` : "");
  const restoreTarget = (): "pip" | "expanded" => props.restoreMode ?? "pip";

  const renderExpandedDialog = () => (
    <div
      class="terminal-pip-expanded-backdrop"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) props.onModeChange("pip");
      }}
    >
      <div
        class="terminal-pip-expanded-dialog"
        role="dialog"
        aria-label={`${props.cliLabel} 终端交互窗口`}
      >
        <div class="terminal-pip-expanded-head">
          <span class="terminal-pip-expanded-title">
            <span class={["terminal-pip-dot", toneClass()]} aria-hidden="true" />
            <IconTerminal size={13} />
            <span>{props.cliLabel}</span>
          </span>
          <Show when={props.statusSummary}>
            <span class="terminal-pip-expanded-summary" title={props.statusSummary}>
              {props.statusSummary}
            </span>
          </Show>
          <Show when={props.agentStateLabel}>
            <span class={["terminal-pip-state-chip", toneClass()]}>{props.agentStateLabel}</span>
          </Show>
          <div class="terminal-pip-expanded-actions">
            <button
              type="button"
              hidden={isMobileViewport()}
              class="terminal-pip-action-btn"
              title="缩回右下角画中画小窗"
              onClick={() => props.onModeChange("pip")}
            >
              <IconCollapsePip size={12} />
              <span>画中画</span>
            </button>
            <button
              type="button"
              class="terminal-pip-icon-btn"
              title="最小化为状态胶囊"
              aria-label="最小化为状态胶囊"
              onClick={() => props.onModeChange("minimized")}
            >
              <IconMinimize size={13} />
            </button>
          </div>
        </div>
        <div
          ref={(el) => props.onTerminalBodyRef?.(el)}
          class="terminal-pip-expanded-body"
        >
          <WorkspaceTerminal
            cliKind={props.cliKind}
            threadId={props.threadId}
            cwd={props.cwd}
            initCommand={props.initCommand}
            altScreen={props.altScreen}
            autoFocus={props.focused !== false}
            freezeFit={false}
            statusSummary={props.statusSummary}
            agentStateLabel={props.agentStateLabel}
            agentStateTone={props.agentStateTone}
            fontSize={props.fontSize}
          />
        </div>
      </div>
    </div>
  );

  return (
    <>
      <Show when={!isMobileViewport() && props.mode === "minimized"}>
        <div
          class={[
            "terminal-pip-pill",
            toneClass(),
            { attention: !!props.attention },
          ]}
          role="region"
          aria-label={`${props.cliLabel} 终端状态`}
        >
          <button
            type="button"
            class="terminal-pip-pill-main"
            title={
              restoreTarget() === "expanded"
                ? `恢复放大 ${props.cliLabel} 终端`
                : `展开 ${props.cliLabel} 画中画小窗`
            }
            onClick={() => props.onModeChange(restoreTarget())}
          >
            <span class={["terminal-pip-dot", toneClass()]} aria-hidden="true" />
            <IconTerminal size={13} />
            <span class="terminal-pip-pill-label">{props.cliLabel}</span>
            <Show when={props.agentStateLabel}>
              <span class="terminal-pip-pill-state">· {props.agentStateLabel}</span>
            </Show>
          </button>
          <button
            type="button"
            class="terminal-pip-pill-expand"
            title={
              restoreTarget() === "expanded"
                ? `以画中画小窗打开 ${props.cliLabel} 终端`
                : `直接放大 ${props.cliLabel} 终端进行操作`
            }
            aria-label={restoreTarget() === "expanded" ? "切换为画中画小窗" : "放大终端"}
            onClick={(e) => {
              e.stopPropagation();
              props.onModeChange(restoreTarget() === "expanded" ? "pip" : "expanded");
            }}
          >
            <Show when={restoreTarget() === "expanded"} fallback={<IconExpand size={12} />}>
              <IconCollapsePip size={12} />
            </Show>
          </button>
        </div>
      </Show>

      <Show when={props.mode === "pip"}>
        <section
          class={[
            "terminal-pip-card",
            `corner-${corner()}`,
            toneClass(),
            { dragging: dragPos() !== null, attention: !!props.attention },
          ]}
          style={cardStyle()}
          aria-label={`${props.cliLabel} 画中画终端`}
        >
          <div
            class="terminal-pip-resize-grip"
            title="拖拽调整画中画尺寸"
            onPointerDown={startCornerResize}
          />
          <header
            class="terminal-pip-head"
            title="拖动移动位置，松手自动吸附四角"
            onPointerDown={startHeaderDrag}
          >
            <span class={["terminal-pip-dot", toneClass()]} aria-hidden="true" />
            <span class="terminal-pip-title">{props.cliLabel}</span>
            <Show when={props.agentStateLabel}>
              <span class={["terminal-pip-state-chip", toneClass()]}>{props.agentStateLabel}</span>
            </Show>
            <div class="terminal-pip-head-actions">
              <button
                type="button"
                class="terminal-pip-icon-btn"
                title="放大终端并直接操作"
                aria-label="放大终端"
                onClick={() => props.onModeChange("expanded")}
              >
                <IconExpand size={12} />
              </button>
              <button
                type="button"
                class="terminal-pip-icon-btn"
                title="最小化为状态胶囊"
                aria-label="最小化画中画"
                onClick={() => props.onModeChange("minimized")}
              >
                <IconMinimize size={12} />
              </button>
            </div>
          </header>
          <div class="terminal-pip-viewport">
            <div
              class="terminal-pip-stage"
              style={{ transform: `scale(${pipScale().toFixed(4)})` }}
            >
              <WorkspaceTerminal
                cliKind={props.cliKind}
                threadId={props.threadId}
                cwd={props.cwd}
                initCommand={props.initCommand}
                altScreen={props.altScreen}
                autoFocus={false}
                freezeFit
                hideStatus
                statusSummary={props.statusSummary}
                agentStateLabel={props.agentStateLabel}
                agentStateTone={props.agentStateTone}
                fontSize={props.fontSize}
              />
            </div>
            <div
              class="terminal-pip-click-shield"
              role="button"
              tabindex={0}
              title={`点击放大 ${props.cliLabel} 终端进行操作`}
              aria-label={`点击放大 ${props.cliLabel} 终端`}
              onClick={() => props.onModeChange("expanded")}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  props.onModeChange("expanded");
                }
              }}
            >
              <span class="terminal-pip-hover-cta">
                <IconExpand size={12} />
                <span>点击放大操作</span>
              </span>
            </div>
          </div>
        </section>
      </Show>

      <Show when={props.mode === "expanded"}>
        {renderExpandedDialog()}
      </Show>
    </>
  );
}
