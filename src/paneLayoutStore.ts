import { createSignal } from "solid-js";

export interface PaneColumn {
  id: string;
  /** 归一化列宽权重（全部列求和为 1） */
  size: number;
  /** 本列已打开的根会话 ID（全局任一根会话同时最多只存在于一列） */
  tabIds: string[];
  /** 本列当前激活的根标签 ID（null = 首页/新建会话） */
  activeTabId: string | null;
  /** 本列当前展示的具体 threadId（可为根会话或某个 Stage/子 Agent；null = 首页） */
  activeThreadId: string | null;
}

export interface PaneColumnsState {
  columns: PaneColumn[];
  focusedColumnId: string;
}

export type DraggedTabPayload =
  | { kind: "tab"; tabId: string; sourceColumnId: string }
  | { kind: "group"; groupKey: string; sourceColumnId: string };

export const PANE_COLUMNS_STORAGE_KEY = "fd:paneColumns:v1";
export const MIN_PANE_COLUMN_WIDTH = 340;
export const MAX_PANE_COLUMNS = 6;

let columnIdSeq = 1;
function nextColumnId(existing: readonly PaneColumn[]): string {
  const used = new Set(existing.map((c) => c.id));
  while (used.has(`col-${columnIdSeq}`)) columnIdSeq += 1;
  const id = `col-${columnIdSeq}`;
  columnIdSeq += 1;
  return id;
}

export function normalizeColumnSizes(columns: PaneColumn[]): PaneColumn[] {
  if (columns.length === 0) return columns;
  const minWeight = Math.min(0.15, 1 / (columns.length * 2));
  const clamped = columns.map((c) => ({
    ...c,
    size: Number.isFinite(c.size) && c.size > 0 ? Math.max(minWeight, c.size) : 1 / columns.length,
  }));
  const sum = clamped.reduce((acc, c) => acc + c.size, 0) || 1;
  return clamped.map((c) => ({ ...c, size: c.size / sum }));
}

export function createInitialPaneState(
  initialTabs: string[] = [],
  initialActiveTabId: string | null = null,
  initialActiveThreadId: string | null = null,
): PaneColumnsState {
  const seen = new Set<string>();
  const dedupedTabs: string[] = [];
  for (const id of initialTabs) {
    if (typeof id === "string" && id && !seen.has(id)) {
      seen.add(id);
      dedupedTabs.push(id);
    }
  }
  const activeTabId = initialActiveTabId && seen.has(initialActiveTabId) ? initialActiveTabId : null;
  const activeThreadId = initialActiveThreadId || activeTabId;
  return {
    columns: [
      {
        id: "col-1",
        size: 1,
        tabIds: dedupedTabs,
        activeTabId,
        activeThreadId: activeTabId ? activeThreadId : null,
      },
    ],
    focusedColumnId: "col-1",
  };
}

export function canAddPaneColumn(columnCount: number, hostWidthPx: number): boolean {
  if (columnCount >= MAX_PANE_COLUMNS) return false;
  if (hostWidthPx <= 0) return true;
  return hostWidthPx / (columnCount + 1) >= MIN_PANE_COLUMN_WIDTH;
}

/**
 * 纯状态转换：向左或向右新开一列。
 * - 若提供 tabId 且源列有 >=2 个标签，把该标签移入新列并激活。
 * - 若源列仅剩该 1 个标签且当前只有 1 列，保留该标签在原列，新列展示首页/新建会话页。
 * - 若当前已有 >=2 列且源列仅剩这 1 个标签，移动后再塌缩原列没有净变化，返回 null 表示无需操作。
 */
export function splitColumnPure(
  prev: PaneColumnsState,
  options: {
    anchorColumnId?: string;
    side?: "left" | "right";
    moveTabId?: string | null;
    openThreadId?: string | null;
    openTabRootId?: string | null;
    hostWidthPx?: number;
  } = {},
): PaneColumnsState | null {
  const hostWidth = options.hostWidthPx ?? 0;
  if (!canAddPaneColumn(prev.columns.length, hostWidth)) return null;

  const side = options.side ?? "right";
  const anchorIdx = options.anchorColumnId
    ? prev.columns.findIndex((c) => c.id === options.anchorColumnId)
    : prev.columns.findIndex((c) => c.id === prev.focusedColumnId);
  const safeAnchorIdx = anchorIdx >= 0 ? anchorIdx : prev.columns.length - 1;

  // 场景 A：把已有标签移到新列
  if (options.moveTabId) {
    const tabId = options.moveTabId;
    const srcIdx = prev.columns.findIndex((c) => c.tabIds.includes(tabId));
    if (srcIdx >= 0) {
      const srcCol = prev.columns[srcIdx];
      // 新会话永远全屏，严禁产生空白新会话分屏列；源列仅剩 <=1 个标签时一律不允许拆出新屏
      if (srcCol.tabIds.length <= 1) {
        return null;
      }

      // 源列有 >=2 个标签：从源列移出并放到新列
      const tabIdx = srcCol.tabIds.indexOf(tabId);
      const remaining = srcCol.tabIds.filter((id) => id !== tabId);
      const nextSrcActiveTab =
        srcCol.activeTabId === tabId
          ? (remaining[tabIdx] ?? remaining[tabIdx - 1] ?? null)
          : srcCol.activeTabId;
      const nextSrcActiveThread =
        srcCol.activeTabId === tabId ? nextSrcActiveTab : srcCol.activeThreadId;
      const movedActiveThread =
        srcCol.activeTabId === tabId && srcCol.activeThreadId
          ? srcCol.activeThreadId
          : tabId;

      const newId = nextColumnId(prev.columns);
      const cols = prev.columns.map((c, idx) =>
        idx === srcIdx
          ? {
              ...c,
              tabIds: remaining,
              activeTabId: nextSrcActiveTab,
              activeThreadId: nextSrcActiveThread,
            }
          : { ...c },
      );

      const anchorCol = cols[safeAnchorIdx];
      const half = anchorCol.size / 2;
      cols[safeAnchorIdx] = { ...anchorCol, size: half };
      const newCol: PaneColumn = {
        id: newId,
        size: half,
        tabIds: [tabId],
        activeTabId: tabId,
        activeThreadId: movedActiveThread,
      };
      const insertAt = side === "left" ? safeAnchorIdx : safeAnchorIdx + 1;
      cols.splice(insertAt, 0, newCol);
      return {
        columns: normalizeColumnSizes(cols),
        focusedColumnId: newId,
      };
    }
  }

  // 场景 B：直接在新分屏列打开指定会话（例如从全部会话列表点「右侧分屏打开」）；严禁创建空白新会话分屏列
  const targetRoot = options.openTabRootId ?? options.openThreadId ?? null;
  const targetThread = options.openThreadId ?? targetRoot;
  if (!targetRoot) return null;

  const newId = nextColumnId(prev.columns);
  const cols = prev.columns.map((c) => ({ ...c }));

  // 若指定会话已在某列打开，转为把该标签移到新列（若该列仅剩 1 个标签则返回 null）
  const existingIdx = cols.findIndex((c) => c.tabIds.includes(targetRoot));
  if (existingIdx >= 0) {
    return splitColumnPure(prev, {
      anchorColumnId: options.anchorColumnId,
      side,
      moveTabId: targetRoot,
      hostWidthPx: hostWidth,
    });
  }

  // 当前锚点列尚无任何已打开会话时，不创建空白分屏列
  if (cols[safeAnchorIdx].tabIds.length === 0) return null;

  const anchorCol = cols[safeAnchorIdx];
  const half = anchorCol.size / 2;
  cols[safeAnchorIdx] = { ...anchorCol, size: half };
  const newCol: PaneColumn = {
    id: newId,
    size: half,
    tabIds: [targetRoot],
    activeTabId: targetRoot,
    activeThreadId: targetThread,
  };
  const insertAt = side === "left" ? safeAnchorIdx : safeAnchorIdx + 1;
  cols.splice(insertAt, 0, newCol);
  return {
    columns: normalizeColumnSizes(cols),
    focusedColumnId: newId,
  };
}

/**
 * 纯状态转换：将标签移至已有目标列（并聚焦目标列、激活该标签）。
 * 若源列移出后为空且当前存在多列，自动塌缩源列并把宽度并回邻列。
 */
export function moveTabToColumnPure(
  prev: PaneColumnsState,
  tabId: string,
  targetColumnId: string,
  insertTarget?: { tabId: string; after: boolean },
): PaneColumnsState | null {
  const dstIdx = prev.columns.findIndex((c) => c.id === targetColumnId);
  if (dstIdx === -1) return null;
  const srcIdx = prev.columns.findIndex((c) => c.tabIds.includes(tabId));
  if (srcIdx === dstIdx && !insertTarget) {
    // 已在目标列：只需聚焦该列并激活该标签
    const col = prev.columns[dstIdx];
    const nextCols = prev.columns.map((c, i) =>
      i === dstIdx
        ? {
            ...c,
            activeTabId: tabId,
            activeThreadId: c.activeTabId === tabId && c.activeThreadId ? c.activeThreadId : tabId,
          }
        : c,
    );
    return {
      columns: nextCols,
      focusedColumnId: col.id,
    };
  }

  let movedActiveThread = tabId;
  const cols = prev.columns.map((c) => ({ ...c, tabIds: [...c.tabIds] }));

  if (srcIdx >= 0) {
    const srcCol = cols[srcIdx];
    if (srcCol.activeTabId === tabId && srcCol.activeThreadId) {
      movedActiveThread = srcCol.activeThreadId;
    }
    const oldIdx = srcCol.tabIds.indexOf(tabId);
    srcCol.tabIds = srcCol.tabIds.filter((id) => id !== tabId);
    if (srcCol.activeTabId === tabId) {
      const fallback = srcCol.tabIds[oldIdx] ?? srcCol.tabIds[oldIdx - 1] ?? null;
      srcCol.activeTabId = fallback;
      srcCol.activeThreadId = fallback;
    }
  }

  const dstCol = cols[dstIdx];
  dstCol.tabIds = dstCol.tabIds.filter((id) => id !== tabId);
  if (insertTarget) {
    const anchor = dstCol.tabIds.indexOf(insertTarget.tabId);
    if (anchor >= 0) {
      dstCol.tabIds.splice(insertTarget.after ? anchor + 1 : anchor, 0, tabId);
    } else {
      dstCol.tabIds.push(tabId);
    }
  } else {
    dstCol.tabIds.push(tabId);
  }
  dstCol.activeTabId = tabId;
  dstCol.activeThreadId = movedActiveThread;

  // 若源列不同且变空，自动塌缩源列并把宽度并回邻列
  let finalCols = cols;
  if (srcIdx >= 0 && srcIdx !== dstIdx && cols[srcIdx].tabIds.length === 0 && cols.length > 1) {
    const freedSize = cols[srcIdx].size;
    const neighborIdx = srcIdx > 0 ? srcIdx - 1 : 1;
    cols[neighborIdx].size += freedSize;
    finalCols = cols.filter((_, i) => i !== srcIdx);
  }

  return {
    columns: normalizeColumnSizes(finalCols),
    focusedColumnId: targetColumnId,
  };
}

/**
 * 纯状态转换：将多个标签（如整个项目分组）批量移至目标列或新建右侧列。
 */
export function moveTabsBatchPure(
  prev: PaneColumnsState,
  tabIds: readonly string[],
  targetColumnId: string | "new-right",
  hostWidthPx = 0,
): PaneColumnsState | null {
  const uniqueTabs = [...new Set(tabIds)].filter(Boolean);
  if (uniqueTabs.length === 0) return null;
  const moveSet = new Set(uniqueTabs);

  if (targetColumnId === "new-right") {
    if (!canAddPaneColumn(prev.columns.length, hostWidthPx)) return null;
    // 若移动这些标签会让唯一来源列变空且已有多列，避免空转
    const cols = prev.columns.map((c) => ({ ...c, tabIds: [...c.tabIds] }));
    const nonEmptyAfter = cols.filter((c) => c.tabIds.some((id) => !moveSet.has(id)));
    if (nonEmptyAfter.length === 0) return null;

    let leadActiveTab: string | null = null;
    let leadActiveThread: string | null = null;
    for (const c of cols) {
      if (c.activeTabId && moveSet.has(c.activeTabId)) {
        leadActiveTab = c.activeTabId;
        leadActiveThread = c.activeThreadId ?? c.activeTabId;
      }
      const nextIds = c.tabIds.filter((id) => !moveSet.has(id));
      if (nextIds.length !== c.tabIds.length) {
        c.tabIds = nextIds;
        if (c.activeTabId && moveSet.has(c.activeTabId)) {
          c.activeTabId = nextIds[0] ?? null;
          c.activeThreadId = c.activeTabId;
        }
      }
    }
    const kept = cols.filter((c) => c.tabIds.length > 0);
    if (kept.length === 0) return null;
    const newId = nextColumnId(prev.columns);
    const last = kept[kept.length - 1];
    const half = last.size / 2;
    last.size = half;
    kept.push({
      id: newId,
      size: half,
      tabIds: uniqueTabs,
      activeTabId: leadActiveTab ?? uniqueTabs[0],
      activeThreadId: leadActiveThread ?? leadActiveTab ?? uniqueTabs[0],
    });
    return {
      columns: normalizeColumnSizes(kept),
      focusedColumnId: newId,
    };
  }

  const dstIdx = prev.columns.findIndex((c) => c.id === targetColumnId);
  if (dstIdx === -1) return null;
  const cols = prev.columns.map((c) => ({ ...c, tabIds: [...c.tabIds] }));
  let leadActiveTab: string | null = null;
  let leadActiveThread: string | null = null;

  for (let i = 0; i < cols.length; i += 1) {
    if (i === dstIdx) continue;
    const c = cols[i];
    if (c.activeTabId && moveSet.has(c.activeTabId)) {
      leadActiveTab = c.activeTabId;
      leadActiveThread = c.activeThreadId ?? c.activeTabId;
    }
    const nextIds = c.tabIds.filter((id) => !moveSet.has(id));
    if (nextIds.length !== c.tabIds.length) {
      c.tabIds = nextIds;
      if (c.activeTabId && moveSet.has(c.activeTabId)) {
        c.activeTabId = nextIds[0] ?? null;
        c.activeThreadId = c.activeTabId;
      }
    }
  }

  const dstCol = cols[dstIdx];
  const existing = new Set(dstCol.tabIds);
  for (const id of uniqueTabs) {
    if (!existing.has(id)) {
      dstCol.tabIds.push(id);
      existing.add(id);
    }
  }
  dstCol.activeTabId = leadActiveTab ?? uniqueTabs[0];
  dstCol.activeThreadId = leadActiveThread ?? dstCol.activeTabId;

  const finalCols: PaneColumn[] = [];
  let collapsedWidth = 0;
  for (let i = 0; i < cols.length; i += 1) {
    if (i !== dstIdx && cols[i].tabIds.length === 0) {
      collapsedWidth += cols[i].size;
    } else {
      finalCols.push(cols[i]);
    }
  }
  if (collapsedWidth > 0) {
    const newDst = finalCols.find((c) => c.id === targetColumnId);
    if (newDst) newDst.size += collapsedWidth;
  }

  return {
    columns: normalizeColumnSizes(finalCols),
    focusedColumnId: targetColumnId,
  };
}

/**
 * 纯状态转换：关闭指定分屏列，将其剩余标签合并回相邻列（优先左侧邻列；关闭第 0 列时合并至右侧邻列）。
 */
export function closeColumnMergePure(
  prev: PaneColumnsState,
  columnId: string,
): PaneColumnsState | null {
  if (prev.columns.length <= 1) return null;
  const idx = prev.columns.findIndex((c) => c.id === columnId);
  if (idx === -1) return null;

  const closing = prev.columns[idx];
  const targetIdx = idx > 0 ? idx - 1 : 1;
  const cols = prev.columns.map((c) => ({ ...c, tabIds: [...c.tabIds] }));
  const target = cols[targetIdx];

  const existing = new Set(target.tabIds);
  for (const id of closing.tabIds) {
    if (!existing.has(id)) {
      target.tabIds.push(id);
      existing.add(id);
    }
  }
  if (!target.activeTabId && closing.activeTabId) {
    target.activeTabId = closing.activeTabId;
    target.activeThreadId = closing.activeThreadId ?? closing.activeTabId;
  }
  target.size += closing.size;

  const remaining = cols.filter((_, i) => i !== idx);
  const nextFocused =
    prev.focusedColumnId === columnId ? target.id : prev.focusedColumnId;
  return {
    columns: normalizeColumnSizes(remaining),
    focusedColumnId: remaining.some((c) => c.id === nextFocused) ? nextFocused : remaining[0].id,
  };
}

/**
 * 纯状态转换：拖动相邻两列之间的竖向分隔条，只调整这两列宽度，不联动影响其它列。
 */
export function resizeColumnPairPure(
  prev: PaneColumnsState,
  leftIndex: number,
  deltaPx: number,
  hostWidthPx: number,
): PaneColumnsState | null {
  if (leftIndex < 0 || leftIndex >= prev.columns.length - 1 || hostWidthPx <= 0) return null;
  const left = prev.columns[leftIndex];
  const right = prev.columns[leftIndex + 1];
  const pairWeight = left.size + right.size;
  const minWeight = Math.min(pairWeight * 0.45, MIN_PANE_COLUMN_WIDTH / hostWidthPx);
  const deltaWeight = deltaPx / hostWidthPx;
  const nextLeft = Math.max(minWeight, Math.min(pairWeight - minWeight, left.size + deltaWeight));
  const nextRight = pairWeight - nextLeft;
  const cols = prev.columns.map((c, idx) => {
    if (idx === leftIndex) return { ...c, size: nextLeft };
    if (idx === leftIndex + 1) return { ...c, size: nextRight };
    return c;
  });
  return { ...prev, columns: cols };
}

export function equalizeColumnsPure(prev: PaneColumnsState): PaneColumnsState {
  if (prev.columns.length <= 1) return prev;
  const size = 1 / prev.columns.length;
  return {
    ...prev,
    columns: prev.columns.map((c) => ({ ...c, size })),
  };
}

// ===== Shared UI Drag / Host Width Signals =====
const [paneHostWidth, setPaneHostWidth] = createSignal(0);
const [draggedTabState, setDraggedTabState] = createSignal<DraggedTabPayload | null>(null);

export {
  paneHostWidth,
  setPaneHostWidth,
  draggedTabState,
  setDraggedTabState,
};

export function readPersistedPaneColumns(
  fallbackTabs: string[],
  fallbackActiveThreadId: string | null,
): PaneColumnsState {
  try {
    const raw = localStorage.getItem(PANE_COLUMNS_STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as Partial<PaneColumnsState> | null;
      if (parsed && Array.isArray(parsed.columns) && parsed.columns.length > 0) {
        const seenTabs = new Set<string>();
        const seenCols = new Set<string>();
        const validCols: PaneColumn[] = [];
        for (const col of parsed.columns) {
          if (!col || typeof col.id !== "string" || !col.id || seenCols.has(col.id)) continue;
          seenCols.add(col.id);
          const tabIds: string[] = [];
          if (Array.isArray(col.tabIds)) {
            for (const tid of col.tabIds) {
              if (typeof tid === "string" && tid && !seenTabs.has(tid)) {
                seenTabs.add(tid);
                tabIds.push(tid);
              }
            }
          }
          const activeTabId =
            typeof col.activeTabId === "string" && tabIds.includes(col.activeTabId)
              ? col.activeTabId
              : null;
          const activeThreadId =
            typeof col.activeThreadId === "string" && col.activeThreadId
              ? col.activeThreadId
              : activeTabId;
          validCols.push({
            id: col.id,
            size: typeof col.size === "number" && Number.isFinite(col.size) && col.size > 0 ? col.size : 1,
            tabIds,
            activeTabId,
            activeThreadId: activeTabId ? activeThreadId : null,
          });
        }
        if (validCols.length > 0) {
          // 同步推进 columnIdSeq，避免后续新列 ID 冲突
          for (const c of validCols) {
            const match = /^col-(\d+)$/.exec(c.id);
            if (match) columnIdSeq = Math.max(columnIdSeq, Number(match[1]) + 1);
          }
          const normalized = normalizeColumnSizes(validCols);
          const focused =
            typeof parsed.focusedColumnId === "string" && normalized.some((c) => c.id === parsed.focusedColumnId)
              ? parsed.focusedColumnId
              : normalized[0].id;
          return { columns: normalized, focusedColumnId: focused };
        }
      }
    }
  } catch {
    // ignore storage corruption
  }
  const activeRoot = fallbackActiveThreadId && fallbackTabs.includes(fallbackActiveThreadId)
    ? fallbackActiveThreadId
    : null;
  return createInitialPaneState(fallbackTabs, activeRoot, fallbackActiveThreadId);
}
