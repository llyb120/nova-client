import { isMobileViewport } from "../responsive";
import { createEffect, createMemo, createSignal, Errored, lazy, Loading, onCleanup, onSettled, Show } from "solid-js";
import {
  columnIndexById,
  focusColumn,
  focusedColumn,
  focusedColumnId,
  paneColumns,
  projectColor,
  projectKeyForThread,
  projectShortName,
  visibleThreadsList,
} from "../sessionTabsStore";
import { isPendingThreadId, isSubagentThread, state } from "../store";
import { rightDockShowTimeline, setRightDockShowTimeline } from "../timeMachineState";
import { setWorkspaceLayout, workspaceLayout } from "../workspaceLayout";
import { GlobalTitlebarTools } from "./SessionTabs";
import { TimeMachinePanel } from "./TimeMachinePanel";
import { useWindowDragRegion, WindowControls } from "./TitleBar";
import { IconChevron, IconChevronLeft, IconFolder } from "./icons";

const WorkspacePanel = lazy(() => import("./WorkspacePanel"));

/** 当全局唯一右侧栏展开时为 true（始终以停靠推挤式展开，不覆盖聊天区），此时接管窗口右上角 44px 顶栏与窗口控制按钮。 */
const [rightDockDocked, setRightDockDocked] = createSignal(false);
export { rightDockDocked };

export interface GlobalRightDockProps {
  onOpenStarlinkSettings?: () => void;
  onBackReady?: (dismiss: () => void) => void;
}

const MIN_DOCK_WIDTH = 280;
const MIN_PANE_WIDTH_WITH_DOCK = 220;

function calcDockedWidth(vw: number, ratio: number | null | undefined, colCount: number): number {
  const desired = ratio ? Math.round(vw * ratio) : 420;
  const maxForPanes = Math.max(MIN_DOCK_WIDTH, vw - 52 - Math.max(1, colCount) * MIN_PANE_WIDTH_WITH_DOCK);
  const maxAllowed = Math.min(Math.round(vw * 0.65), maxForPanes);
  return Math.min(maxAllowed, Math.max(MIN_DOCK_WIDTH, desired));
}

/**
 * 全窗唯一右侧侧边栏（始终以停靠推挤式展开，与原版体验一致，不覆盖内容区）：
 * - 实时跟随当前获得焦点的分屏列（支持普通聊天与 CLI 会话）
 * - 顶部 44px 标题栏显示当前焦点归属（分屏序号 / 项目色点 / 会话名）+ 全局工具 + 窗口控制按钮
 */
export function GlobalRightDock(props: GlobalRightDockProps) {
  let headerEl: HTMLElement | undefined;
  let dockEl: HTMLElement | undefined;
  useWindowDragRegion(() => headerEl);

  const [fileRequest, setFileRequest] = createSignal<{ path: string; line?: number } | null>(null);
  const [windowWidth, setWindowWidth] = createSignal(typeof window !== "undefined" ? window.innerWidth : 1440);
  const [dockWidth, setDockWidth] = createSignal(420);

  // 同步用户保存的宽度比例、窗口宽度与当前分屏列数
  onSettled(() => {
    const syncWidth = () => {
      const vw = window.innerWidth;
      setWindowWidth(vw);
      setDockWidth(calcDockedWidth(vw, workspaceLayout.widthRatio, paneColumns().length));
    };
    syncWidth();
    window.addEventListener("resize", syncWidth);
    return () => window.removeEventListener("resize", syncWidth);
  });

  createEffect(
    () => [workspaceLayout.widthRatio, windowWidth(), paneColumns().length] as const,
    ([ratio, vw, cols]) => {
      setDockWidth(calcDockedWidth(vw, ratio, cols));
    },
  );

  const focusedThreadId = createMemo(() => {
    const colThread = focusedColumn()?.activeThreadId ?? state.currentId;
    if (!colThread || isPendingThreadId(colThread)) return null;
    return colThread;
  });

  const focusedMeta = createMemo(() => {
    const id = focusedThreadId();
    return id ? state.threads.find((t) => t.id === id) ?? null : null;
  });

  const isSubagent = () => isSubagentThread(focusedThreadId());
  const isGuestRoam = () => focusedMeta()?.roamingRole === "guest";
  const isCliThread = () => !!focusedMeta()?.terminalThread;
  const isFireThread = () => /^\[Fire\]/.test(focusedMeta()?.title ?? "");
  const canShowDockForThread = () => !!focusedThreadId() && !isSubagent() && !isGuestRoam();
  const canTimeline = () => canShowDockForThread() && !isCliThread() && !isFireThread();

  // 全局打开文件预览事件：自动聚焦对应分屏列，切回工作区文件页并打开该文件
  onSettled(() => {
    const onPreviewFile = (event: Event) => {
      const detail = (event as CustomEvent<string | { path: string; line?: number; threadId?: string }>).detail;
      const target = typeof detail === "string" ? { path: detail } : detail;
      if (!target || typeof target.path !== "string") return;
      if (target.threadId) {
        const ownerCol = paneColumns().find((c) => c.activeThreadId === target.threadId);
        if (ownerCol && ownerCol.id !== focusedColumnId()) {
          void focusColumn(ownerCol.id);
        }
      }
      const targetThread = target.threadId ?? focusedThreadId();
      if (!targetThread || isSubagentThread(targetThread)) return;
      setRightDockShowTimeline(false);
      setFileRequest({ path: target.path, line: target.line });
      setWorkspaceLayout({ open: true, mode: "files" });
    };
    window.addEventListener("nova:preview-file", onPreviewFile);
    return () => window.removeEventListener("nova:preview-file", onPreviewFile);
  });

  createEffect(focusedThreadId, () => {
    setFileRequest(null);
  });

  // 切到不支持分支时间线的会话（如 CLI 会话）时，自动回落到工作区文件/Git 面板
  createEffect(
    () => rightDockShowTimeline() && !canTimeline(),
    (unsupported) => {
      if (unsupported) setRightDockShowTimeline(false);
    },
  );

  const isVisible = createMemo(() => workspaceLayout.open && canShowDockForThread());
  createEffect(isVisible, (docked) => {
    setRightDockDocked(docked);
  });
  onCleanup(() => setRightDockDocked(false));

  const attribution = createMemo(() => {
    const meta = focusedMeta();
    if (!meta) return null;
    const visible = visibleThreadsList(state.threads);
    const pKey = projectKeyForThread(visible, meta);
    const colIdx = columnIndexById(focusedColumnId());
    return {
      colLabel: paneColumns().length > 1 ? `第 ${colIdx + 1} 屏` : "",
      projectName: projectShortName(pKey),
      color: projectColor(pKey),
      title: meta.title || "未命名会话",
    };
  });

  const closeDock = () => {
    setFileRequest(null);
    setRightDockShowTimeline(false);
    setWorkspaceLayout({ open: false });
  };

  const [toolsOpen, setToolsOpen] = createSignal(false);
  const hideTools = () => { setToolsOpen(false); };
  createEffect(() => [isMobileViewport(), focusedThreadId(), isVisible()] as const, hideTools);
  let dismissPanel: ((back: boolean) => void) | undefined;
  const dismiss = (back: boolean) => {
    if (toolsOpen()) hideTools();
    else if (rightDockShowTimeline()) setRightDockShowTimeline(false);
    else if (dismissPanel) dismissPanel(back);
    else closeDock();
  };
  props.onBackReady?.(() => dismiss(true));

  let resizeFrame = 0;
  onCleanup(() => { if (resizeFrame) cancelAnimationFrame(resizeFrame); });
  const handleResizePointerDown = (e: PointerEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const target = e.currentTarget as HTMLElement;
    target.setPointerCapture(e.pointerId);
    document.body.classList.add("pane-resizing");
    const onMove = (ev: PointerEvent) => {
      if (!dockEl) return;
      const vw = window.innerWidth;
      const maxForPanes = Math.max(MIN_DOCK_WIDTH, vw - 52 - Math.max(1, paneColumns().length) * MIN_PANE_WIDTH_WITH_DOCK);
      const maxAllowed = Math.min(Math.round(vw * 0.65), maxForPanes);
      const next = Math.min(maxAllowed, Math.max(MIN_DOCK_WIDTH, Math.round(vw - ev.clientX)));
      cancelAnimationFrame(resizeFrame);
      resizeFrame = requestAnimationFrame(() => {
        setDockWidth(next);
        setWorkspaceLayout({ widthRatio: next / vw });
      });
    };
    const cleanup = () => {
      document.body.classList.remove("pane-resizing");
      target.removeEventListener("pointermove", onMove);
      target.removeEventListener("pointerup", cleanup);
      target.removeEventListener("pointercancel", cleanup);
    };
    target.addEventListener("pointermove", onMove);
    target.addEventListener("pointerup", cleanup);
    target.addEventListener("pointercancel", cleanup);
  };

  return (
    <Show when={isVisible()}>
      <aside
        ref={dockEl}
        class="global-right-dock"
        style={{ width: `${dockWidth()}px` }}
        aria-label="当前焦点会话侧边栏"
      >
        <div
          class="global-right-dock-resizer"
          role="separator"
          aria-orientation="vertical"
          aria-label="调整右侧栏宽度"
          onPointerDown={handleResizePointerDown}
        />

        {/* 侧栏专属 44px 顶栏（与主 TitleBar 视觉无缝统一） */}
        <header ref={headerEl} class="global-right-dock-header">
          <Show when={isMobileViewport()}>
            <button type="button" class="mobile-return" onClick={() => dismiss(false)}>
              <IconChevronLeft size={18} />{rightDockShowTimeline() ? "工作区" : "返回会话"}
            </button>
          </Show>
          <Show when={attribution()}>
            {(attr) => (
              <div
                class="dock-attribution"
                title={`${attr().colLabel ? `${attr().colLabel} · ` : ""}${attr().projectName} · ${attr().title}`}
              >
                <span class="dock-attribution-dot" style={{ background: attr().color }} aria-hidden="true" />
                <Show when={attr().colLabel}>
                  <span class="dock-attribution-pane">{attr().colLabel}</span>
                </Show>
                <span class="dock-attribution-proj">{attr().projectName}</span>
                <span class="dock-attribution-sep" aria-hidden="true">·</span>
                <span class="dock-attribution-title">{attr().title}</span>
              </div>
            )}
          </Show>

          <div class="dock-header-controls">
            <Show when={rightDockShowTimeline() && canTimeline()}>
              <button
                type="button"
                class="session-tabs-tool-btn"
                title="切换回文件与 Git 面板"
                aria-label="切换回文件与 Git 面板"
                onClick={() => setRightDockShowTimeline(false)}
              >
                <IconFolder size={13} />
              </button>
            </Show>
            <Show when={isMobileViewport()} fallback={<GlobalTitlebarTools />}>
              <Show when={!rightDockShowTimeline()}>
                <button type="button" class="mobile-tools" aria-expanded={toolsOpen() ? "true" : "false"}
                  onClick={() => setToolsOpen(!toolsOpen())}>工具<IconChevron size={14} open /></button>
              </Show>
            </Show>
            <WindowControls onOpenStarlinkSettings={props.onOpenStarlinkSettings} />
          </div>
        </header>

        <div class="global-right-dock-body">
          <Show keyed when={focusedThreadId()}>
            {(tid) => (
              <Show
                when={rightDockShowTimeline() && canTimeline()}
                fallback={
                  <Errored
                    fallback={(error) => (
                      <div class="workspace-panel is-embedded" aria-label="文件面板">
                        <p role="alert">文件面板加载失败：{String(error())}</p>
                        <button onClick={closeDock}>收起文件面板</button>
                      </div>
                    )}
                  >
                    <Loading fallback={<div class="dock-loading" role="status">正在加载文件面板…</div>}>
                      <WorkspacePanel
                        threadId={tid}
                        request={fileRequest()}
                        mobileToolsOpen={toolsOpen()}
                        hideMobileTools={hideTools}
                        onBackReady={handler => { dismissPanel = handler; }}
                        isCliThread={isCliThread()}
                        embedded
                        canTimeline={canTimeline()}
                        onOpenTimeline={() => setRightDockShowTimeline(true)}
                        onClose={closeDock}
                      />
                    </Loading>
                  </Errored>
                }
              >
                <TimeMachinePanel threadId={tid} onClose={() => setRightDockShowTimeline(false)} />
              </Show>
            )}
          </Show>
        </div>
      </aside>
    </Show>
  );
}
