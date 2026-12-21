import { createEffect, createMemo, createSignal, Errored, For, lazy, Loading, onSettled, Show, untrack } from "solid-js";
import {
  canAddNewColumn,
  columnById,
  equalizeColumns,
  focusColumn,
  focusedColumnId,
  moveGroupToColumn,
  moveTabToColumn,
  paneColumns,
  resizeColumnPair,
  splitColumn,
  tabIdsInGroup,
} from "../sessionTabsStore";
import {
  draggedTabState,
  setDraggedTabState,
  setPaneHostWidth,
} from "../paneLayoutStore";
import { isPendingThreadId, prestartTerminalThread, state } from "../store";
import { ChatView } from "./ChatView";
import { HomeView } from "./HomeView";
import { SessionTabs } from "./SessionTabs";
import { isMobileViewport } from "../responsive";
import { StageRail } from "./StageRail";
import { useWindowDragRegion } from "./TitleBar";

const TerminalSessionView = lazy(() => import("./TerminalSessionView"));

function arraysEqual(a: readonly string[] | undefined, b: readonly string[]): boolean {
  if (!a || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

type BodyDropZone = "left" | "center" | "right" | null;

function PaneColumnItem(props: {
  columnId: string;
  rightDockOpen: boolean;
  onOpenStarlinkSettings?: () => void;
}) {
  let titlebarEl: HTMLElement | undefined;
  useWindowDragRegion(() => titlebarEl);

  const [dropZone, setDropZone] = createSignal<BodyDropZone>(null);

  const cols = () => paneColumns();
  const col = () => columnById(props.columnId);
  const colIndex = () => cols().findIndex((c) => c.id === props.columnId);
  const colCount = () => cols().length;
  const isLastCol = () => colIndex() === colCount() - 1;
  const isFocused = () => focusedColumnId() === props.columnId;

  const activeThreadId = () => {
    const colThread = col()?.activeThreadId ?? null;
    if (
      isFocused() &&
      state.currentId &&
      colThread !== state.currentId &&
      (isPendingThreadId(state.currentId) || !col()?.activeTabId || isPendingThreadId(colThread))
    ) {
      return state.currentId;
    }
    return colThread;
  };
  const activeThreadMeta = createMemo(() => {
    const id = activeThreadId();
    if (!id || isPendingThreadId(id)) return undefined;
    return state.threads.find((t) => t.id === id);
  });
  const isTerminal = () => !!activeThreadMeta()?.terminalThread;

  // 终端/CLI 标签一进入任意分屏即刻预启动 PTY，不等 TerminalSessionView 懒加载或 DOM 挂载完成，
  // 防止未初始化时立即切到别的标签导致终端永远不初始化。
  createEffect(
    () => activeThreadMeta(),
    (meta) => {
      if (meta?.terminalThread) untrack(() => prestartTerminalThread(meta));
    },
  );

  const handleActivateFocus = (e?: Event) => {
    if (e instanceof PointerEvent && e.button === 1) return;
    if (
      e?.target instanceof Element &&
      e.target.closest(".session-tabs-new, .session-tab-close, .session-tab-pin-btn")
    ) {
      return;
    }
    if (!isFocused()) {
      void focusColumn(props.columnId);
    }
  };

  const resolveDropZone = (e: DragEvent): BodyDropZone => {
    const drag = draggedTabState();
    if (!drag) return null;
    const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
    if (rect.width <= 0) return null;
    const ratio = (e.clientX - rect.left) / rect.width;
    const srcCol = columnById(drag.sourceColumnId);
    const canLeaveSource =
      drag.kind === "tab"
        ? !!srcCol && srcCol.tabIds.length > 1
        : !!srcCol && srcCol.tabIds.length > tabIdsInGroup(drag.groupKey, drag.sourceColumnId).length;
    const allowSplit = canAddNewColumn() && canLeaveSource;
    // 严格仅支持左右分屏落区，禁止任何上下横向分屏，且严禁拖出源列唯一标签制造空白分屏
    if (allowSplit && ratio < 0.24) return "left";
    if (allowSplit && ratio > 0.76) return "right";
    if (drag.sourceColumnId !== props.columnId) return "center";
    return null;
  };

  const handleBodyDragOver = (e: DragEvent) => {
    const drag = draggedTabState();
    if (!drag) return;
    const zone = resolveDropZone(e);
    if (!zone) {
      if (dropZone() !== null) setDropZone(null);
      return;
    }
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = "move";
    if (dropZone() !== zone) setDropZone(zone);
  };

  const handleBodyDragLeave = (e: DragEvent) => {
    if (!(e.currentTarget as HTMLElement).contains(e.relatedTarget as Node | null)) {
      setDropZone(null);
    }
  };

  const handleBodyDrop = (e: DragEvent) => {
    const drag = draggedTabState();
    const zone = resolveDropZone(e);
    setDropZone(null);
    if (!drag || !zone) return;
    e.preventDefault();
    e.stopPropagation();
    setDraggedTabState(null);
    if (drag.kind === "tab") {
      if (zone === "left" || zone === "right") {
        void splitColumn({
          anchorColumnId: props.columnId,
          side: zone,
          moveTabId: drag.tabId,
        });
      } else {
        void moveTabToColumn(drag.tabId, props.columnId);
      }
    } else if (drag.kind === "group") {
      if (zone === "left" || zone === "right") {
        void moveGroupToColumn(drag.groupKey, drag.sourceColumnId, "new-right");
      } else {
        void moveGroupToColumn(drag.groupKey, drag.sourceColumnId, props.columnId);
      }
    }
  };

  // 左右分隔条拖动逻辑：放在每列右侧（最后一列不渲染），贯通 y=0 到 y=100%
  const startResize = (e: PointerEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    const leftIdx = colIndex();
    if (leftIdx < 0 || leftIdx >= colCount() - 1) return;
    const target = e.currentTarget as HTMLElement;
    target.setPointerCapture(e.pointerId);
    target.classList.add("is-resizing");
    document.body.classList.add("pane-resizing");
    let lastX = e.clientX;
    let raf = 0;
    let pendingDx = 0;

    const flushResize = () => {
      raf = 0;
      if (pendingDx !== 0) {
        const dx = pendingDx;
        pendingDx = 0;
        resizeColumnPair(leftIdx, dx);
      }
    };
    const onMove = (ev: PointerEvent) => {
      pendingDx += ev.clientX - lastX;
      lastX = ev.clientX;
      if (!raf) raf = requestAnimationFrame(flushResize);
    };
    const cleanup = () => {
      if (raf) cancelAnimationFrame(raf);
      target.classList.remove("is-resizing");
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
    <>
      <section
        class={[
          "pane-column",
          {
            "is-focused": isFocused(),
            "is-multi": colCount() > 1,
          },
        ]}
        style={{ flex: `${col()?.size ?? 1} 1 0%` }}
        data-column-id={props.columnId}
        onPointerDown={handleActivateFocus}
        onFocusIn={handleActivateFocus}
      >
        <header ref={titlebarEl} class={["pane-titlebar", { "is-focused": isFocused() }]}>
          <SessionTabs
            columnId={props.columnId}
            columnIndex={Math.max(0, colIndex())}
            columnCount={colCount()}
            focused={isFocused()}
            showGlobalTools={isLastCol() && !props.rightDockOpen}
            showWindowControls={isLastCol() && !props.rightDockOpen}
            onOpenStarlinkSettings={props.onOpenStarlinkSettings}
          />
        </header>

        <div
          class={["pane-body", { "has-drop-zone": dropZone() !== null }]}
          onDragOver={handleBodyDragOver}
          onDragLeave={handleBodyDragLeave}
          onDrop={handleBodyDrop}
        >
          <Show when={activeThreadId()} fallback={<HomeView />}>
            {(tid) => (
              <Show
                when={isTerminal()}
                fallback={<ChatView threadId={tid()} focused={isFocused()} />}
              >
                <Show keyed when={tid()}>
                  {(termId) => (
                    <Errored
                      fallback={(error) => (
                        <main class="chat terminal-session-view">
                          <p role="alert" class="workspace-error">终端会话加载失败：{String(error())}</p>
                        </main>
                      )}
                    >
                      <Loading fallback={<main class="chat terminal-session-view"><p role="status">正在加载终端…</p></main>}>
                        <TerminalSessionView threadId={termId} focused={isFocused()} />
                      </Loading>
                    </Errored>
                  )}
                </Show>
              </Show>
            )}
          </Show>

          <Show when={!isMobileViewport() && activeThreadId() && !isPendingThreadId(activeThreadId())}>
            <StageRail threadId={activeThreadId()} columnId={props.columnId} />
          </Show>

          {/* 严格仅左右/居中 3 区落点提示（禁止上下横向分屏） */}
          <Show when={dropZone()}>
            {(zone) => (
              <div class={`pane-drop-overlay zone-${zone()}`} aria-hidden="true">
                <div class="pane-drop-ghost">
                  <span>
                    {zone() === "left"
                      ? "在左侧新增分屏"
                      : zone() === "right"
                        ? "在右侧新增分屏"
                        : "移入此分屏"}
                  </span>
                </div>
              </div>
            )}
          </Show>
        </div>
      </section>

      <Show when={!isLastCol()}>
        <div
          class="pane-column-resizer"
          role="separator"
          aria-orientation="vertical"
          aria-label="拖动调整相邻分屏宽度（双击均分）"
          title="拖动调整列宽 · 双击均分所有分屏"
          onPointerDown={startResize}
          onDblClick={(e) => {
            e.preventDefault();
            e.stopPropagation();
            equalizeColumns();
          }}
        />
      </Show>
    </>
  );
}

export function PaneColumnsHost(props: {
  rightDockOpen: boolean;
  onOpenStarlinkSettings?: () => void;
}) {
  let hostEl: HTMLDivElement | undefined;

  onSettled(() => {
    const el = hostEl;
    if (!el) return;
    const sync = () => setPaneHostWidth(el.clientWidth);
    sync();
    const ro = new ResizeObserver(sync);
    ro.observe(el);
    return () => ro.disconnect();
  });

  // 稳定原始列 ID 数组，避免修改 size / activeTabId 时销毁重建整列 DOM（保活 xterm & ChatView）
  const stableColumnIds = createMemo<string[]>((prev) => {
    const next = paneColumns().map((c) => c.id);
    return prev && arraysEqual(prev, next) ? prev : next;
  });

  return (
    <div ref={hostEl} class="pane-columns-host">
      <For each={stableColumnIds()}>
        {(colId) => (
          <PaneColumnItem
            columnId={colId}
            rightDockOpen={props.rightDockOpen}
            onOpenStarlinkSettings={props.onOpenStarlinkSettings}
          />
        )}
      </For>
    </div>
  );
}
