import { For, Show, createEffect, createMemo, createSignal, flush, onCleanup, onSettled, untrack } from "solid-js";
import type { JSX } from "@solidjs/web";
import { optimisticHandoffs, toggleExpanded, traceThreadSwitchLayoutDone } from "../store";
import { promptDisplayOf } from "../promptDisplay";
import { processSegments, splitTurnBody } from "../processDisplay";
import { resolveUserScrollStick } from "../scrollStick";
import { TranscriptHeights } from "../transcriptHeights";
import type { PermissionRequest } from "../types";
import type { Group } from "./TurnGroup";
import { HtmlTurn } from "./HtmlTurn";
import { printedToolProjection, thoughtPrintedProjection } from "../printedToolPresentation";
import type { MarkdownRevealDetail } from "./LongMarkdown";
import "./HtmlTranscript.css";

import type { TranscriptPosition } from "../chatReadingPositions";
export type { TranscriptPosition } from "../chatReadingPositions";

export interface HtmlTranscriptHandle {
  scrollToBottom(): void;
  scrollToGroup(index: number): void;
  revealMatch(itemId: number, query: string): void;
  scrollBy(delta: number): void;
  isAtBottom(): boolean;
  scrollTop(): number;
  maxScrollTop(): number;
  activeGroup(): number;
  hasFocusedInput(): boolean;
}

interface HtmlTranscriptProps {
  threadId: string | null;
  groups: Group[];
  permissions: PermissionRequest[];
  running: boolean;
  readOnly?: boolean;
  loading: boolean;
  loadError?: string | null;
  onRetryLoad?: () => void;
  emptyHint: string;
  preview: boolean;
  onReturnToCurrent: () => void;
  // Only store a small logical anchor when switching away, never a copy of the transcript.
  positions?: Map<string, TranscriptPosition>;
  historyRevision?: string;
  onDropReadingAnchor?: () => void;
  onScroll?: (top: number, max: number, user: boolean) => void;
  loadItems?: (ids: number[]) => Promise<void>;
  historyPager?: { busy: boolean; failed: boolean; load: () => void };
  onSparseTail?: () => void;
  onBrowseDetail?: () => void;
  renderTurnBeforeConclusion?: (group: Group, index: number) => JSX.Element;
  renderTurnExtras?: (group: Group, index: number) => JSX.Element;
  ref?: (handle: HtmlTranscriptHandle) => void;
}

const TOP = 24;
const BOTTOM = 16;

/** Native DOM/selection/scrolling, with only the viewport and one screen either side mounted. */
export function HtmlTranscript(props: HtmlTranscriptProps) {
  let host!: HTMLDivElement;
  let space!: HTMLDivElement;
  const heights = new TranscriptHeights();
  const rows = new Map<number, HTMLDivElement>();
  const rowIndices = new WeakMap<Element, number>();
  const measurements = new Map<number, number>();
  const unmeasured = new Set<number>();
  const [revision, setRevision] = createSignal(0);
  const [session, setSession] = createSignal({});
  const [windowLoading, setWindowLoading] = createSignal(false);
  const [visible, setVisible] = createSignal<number[]>([], {
    equals: (a, b) => a.length === b.length && a.every((value, i) => value === b[i]),
  });
  let frame = 0;
  let firstLayoutQueued = false;
  let measureQueued = false;
  let windowQueued = false;
  let imageGeneration = 0;
  let imageTimeout: ReturnType<typeof setTimeout> | undefined;
  let gateCheck: (() => void) | null = null;
  let disposed = false;
  let observer: ResizeObserver | undefined;
  let width = 0;
  let viewHeight = 0;
  let viewFloatHeight = 0;
  let windowStart = 0, windowEnd = 0;
  let pinsChanged = true;
  let keepBottom = true;
  let syncWheelListener: (() => void) | undefined;
  const setKeepBottom = (next: boolean) => {
    if (keepBottom === next) return;
    keepBottom = next;
    syncWheelListener?.();
  };
  let lastUserDirection: -1 | 0 | 1 = 0;
  let lastDownWheelAt = 0;
  let bottomDirty = true;
  let bottomTop = -1;
  let bottomScrollHeight = -1;
  let bottomClientHeight = -1;
  let bottomViewportCss = -1;
  let bottomDpr = 0;
  let lastTop = 0;
  let lastReportedTop = -1;
  let lastScrollHeight = 0;
  let lastClientHeight = 0;
  let expectedTop: number | undefined;
  let threadId = untrack(() => props.threadId);
  let historyRevision = untrack(() => props.historyRevision);
  let previous: Group[] = [];
  let jump: number | null = null;
  let focused: number | null = null;
  let selected: [number, number] | null = null;
  let detailAnchor: { element: HTMLElement; offset: number } | null = null;
  let readingAnchor: { index: number; inset: number; top: number; explicit?: boolean } | null = null;
  let match: { itemId: number; query: string; pending: boolean } | null = null;
  let markedElement: HTMLElement | null = null;
  let searchPinned = false;
  let highlight: { delete(name: string): void; set(name: string, value: unknown): void } | undefined;
  const maxScroll = () => Math.max(0, host.scrollHeight - host.clientHeight);
  const offset = (index: number) => TOP + heights.offset(index);
  const at = (top: number) => heights.at(Math.max(0, top - TOP));

  function setTop(top: number) {
    const sh = host.scrollHeight;
    const ch = host.clientHeight;
    const limit = Math.max(Math.max(0, sh - ch), host.scrollTop);
    const next = Math.max(0, Math.min(limit, top));
    const before = host.scrollTop;
    // Even an unchanged scrollTop write can cancel native trackpad momentum in WebKit.
    if (Math.abs(before - next) > .5) host.scrollTop = next;
    const after = host.scrollTop;
    // Only record expectedTop when scrollTop actually moved and will emit a browser scroll event;
    // otherwise a stale expectedTop or overwritten lastTop can swallow an in-flight user scroll.
    if (after !== before) expectedTop = lastTop = after;
    lastScrollHeight = sh;
    lastClientHeight = ch;
  }

  const isAtCachedBottom = (top: number, sh: number, ch: number) =>
    bottomTop >= 0 && Math.abs(top - bottomTop) <= 0.01 && sh === bottomScrollHeight && ch === bottomClientHeight;

  // Non-integer DPI + fractional container offsets can make compositor physical-pixel maxScrollTop
  // sit ~0.5–1px below main-thread `scrollHeight - clientHeight`. A downward wheel at the bottom
  // then clamps scrollTop backward by 1 physical pixel; learn that physical container height and
  // never misclassify the downward-wheel boundary clamp as an upward user scroll.
  const isDownWheelBottomClamp = (top: number, prev: number, max: number) =>
    lastDownWheelAt > 0
    && performance.now() - lastDownWheelAt < 250
    && top < prev
    && prev - top <= 2
    && max - top <= 2;

  const recordCompositorBottom = (top: number, sh: number, ch: number) => {
    bottomDpr = window.devicePixelRatio || 1;
    bottomViewportCss = sh - top;
    bottomTop = top;
    bottomScrollHeight = sh;
    bottomClientHeight = ch;
  };

  function pinToBottom(force = false) {
    const dpr = window.devicePixelRatio || 1;
    if (dpr !== bottomDpr) {
      bottomDpr = dpr;
      bottomViewportCss = -1;
      bottomTop = -1;
    }
    const sh = host.scrollHeight;
    const ch = host.clientHeight;
    const max = Math.max(0, sh - ch);
    if ((sh < lastScrollHeight || ch > lastClientHeight) && host.scrollTop < lastTop && max - host.scrollTop <= 2) {
      expectedTop = lastTop = host.scrollTop;
    }
    if (max <= 0) {
      bottomTop = 0;
      bottomScrollHeight = sh;
      bottomClientHeight = ch;
      if (host.scrollTop !== lastTop) expectedTop = lastTop = host.scrollTop;
      lastScrollHeight = sh;
      lastClientHeight = ch;
      return;
    }
    if (isAtCachedBottom(host.scrollTop, sh, ch)) {
      lastScrollHeight = sh;
      lastClientHeight = ch;
      return;
    }
    // At non-integer DPI (e.g. Windows 125%/150%/175%) with a fractional viewport height,
    // integer `scrollHeight - clientHeight` can differ from the browser's true physical-pixel
    // bottom by up to ~1.5px. Do not force a scrollTop write when already within bottom tolerance.
    if (!force && max - host.scrollTop <= 2) {
      lastScrollHeight = sh;
      lastClientHeight = ch;
      return;
    }
    const before = host.scrollTop;
    if (bottomViewportCss > 0) {
      const physTarget = Math.floor((sh - bottomViewportCss) * dpr + 0.1) / dpr;
      if (Math.abs(physTarget - max) <= 2) {
        if (
          physTarget > before + 0.01 ||
          ((sh < lastScrollHeight || ch > lastClientHeight) && before > physTarget + 0.01)
        ) {
          host.scrollTop = physTarget;
        }
      } else {
        bottomViewportCss = -1;
        if (before < sh) host.scrollTop = sh;
      }
    } else if (before < sh) {
      host.scrollTop = sh;
    }
    const after = host.scrollTop;
    bottomTop = after;
    bottomScrollHeight = sh;
    bottomClientHeight = ch;
    lastScrollHeight = sh;
    lastClientHeight = ch;
    if (after !== before) expectedTop = lastTop = after;
  }

  function updateWindow(top: number, force = false) {
    if (!heights.length) { windowStart = windowEnd = 0; setVisible([]); return; }
    const height = viewHeight || host.clientHeight;
    // Refill at the inner half-screen boundary, not on every row boundary.
    // This hysteresis keeps native scrolling DOM-free inside the mounted buffer.
    const withinHysteresis = !force && windowEnd > windowStart && windowEnd <= heights.length
      && (windowStart === 0 || offset(windowStart) <= top - height / 2)
      && (windowEnd === heights.length || offset(windowEnd) >= top + height * 1.5);
    if (withinHysteresis && !pinsChanged) return;
    pinsChanged = false;
    let start = windowStart;
    let end = windowEnd;
    if (!withinHysteresis) {
      start = at(Math.max(0, top - height * 1.5));
      end = at(top + height * 2.5) + 1;
      // Unknown history is estimated at 240px. In a run of tiny messages that
      // would refill only a handful per layout. Use adjacent measured density to
      // mount the next buffer in one batch, without reading any offscreen text.
      if (windowEnd > windowStart && start < windowEnd && end > windowStart) {
        let sum = 0, count = 0;
        for (const index of rows.keys()) {
          if (index >= windowStart && index < windowEnd && !unmeasured.has(index)) { sum += heights.get(index); count++; }
        }
        if (count) {
          const average = Math.max(24, sum / count);
          if (end > windowEnd) end = Math.max(end, Math.min(heights.length, windowEnd + Math.ceil(Math.max(0, top + height * 2.5 - offset(windowEnd)) / average)));
          if (start < windowStart) start = Math.min(start, Math.max(0, windowStart - Math.ceil(Math.max(0, offset(windowStart) - (top - height * 1.5)) / average)));
        }
      }
      windowStart = start;
      windowEnd = end;
    }
    // ponytail: explicit cross-screen selection retains selected turns for native copy;
    // enormous selections can grow DOM. Upgrade to source-offset selection if needed.
    if (selected) { start = Math.min(start, selected[0]); end = Math.max(end, selected[1] + 1); }
    const indices = Array.from({ length: Math.max(0, end - start) }, (_, i) => start + i);
    if (focused !== null && focused < heights.length && !indices.includes(focused)) indices.push(focused);
    for (const [index, row] of rows) {
      if (index < heights.length && row.querySelector("[data-editing]") && !indices.includes(index)) indices.push(index);
    }
    indices.sort((a, b) => a - b);
    setVisible(indices);
  }

  function markMatch() {
    if (!match) return;
    const element = host.querySelector<HTMLElement>(`[data-item-id="${match.itemId}"]`);
    if (!element || element.closest("[data-history-loading]") || element.querySelector(".ht-user-text[aria-busy]")
      || (element === markedElement && !match.pending)) return;
    for (const virtual of element.querySelectorAll<HTMLElement>("[data-markdown-virtual]")) {
      const detail: MarkdownRevealDetail = { query: match.query };
      virtual.dispatchEvent(new CustomEvent("markdown-reveal", { detail }));
      searchPinned = true;
    }
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT, {
      acceptNode: node => node.parentElement?.closest("button, textarea") ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT,
    });
    const ranges: Range[] = [];
    const nodes: { node: Node; start: number; end: number }[] = [];
    let node: Node | null, text = "";
    while ((node = walker.nextNode())) {
      const start = text.length;
      text += node.textContent ?? "";
      nodes.push({ node, start, end: text.length });
    }
    const pattern = new RegExp(match.query.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "giu");
    let nodeIndex = 0;
    for (const hit of text.matchAll(pattern)) {
      const pos = hit.index, length = hit[0].length;
      while (nodeIndex < nodes.length && nodes[nodeIndex].end <= pos) nodeIndex++;
      const start = nodes[nodeIndex];
      let endIndex = nodeIndex;
      while (endIndex < nodes.length && nodes[endIndex].end < pos + length) endIndex++;
      const end = nodes[endIndex];
      if (!start || !end) break;
      const range = document.createRange();
      range.setStart(start.node, pos - start.start);
      range.setEnd(end.node, pos + length - end.start);
      ranges.push(range);
    }
    const css = CSS as typeof CSS & { highlights?: typeof highlight };
    const ctor = (window as unknown as { Highlight?: new (...ranges: Range[]) => unknown }).Highlight;
    highlight = css.highlights;
    highlight?.delete("transcript-search");
    if (ctor && ranges.length) highlight?.set("transcript-search", new ctor(...ranges));
    host.querySelectorAll(".transcript-search-hit").forEach(el => el.classList.remove("transcript-search-hit"));
    element.classList.add("transcript-search-hit");
    markedElement = element;
    if (match.pending && !element.querySelector("[data-history-loading]")) {
      const rect = ranges[0]?.getBoundingClientRect() ?? element.getBoundingClientRect();
      setTop(host.scrollTop + rect.top - host.getBoundingClientRect().top - 32);
      match.pending = false;
    }
  }

  /** Integer layout height. getBoundingClientRect and ResizeObserver's borderBoxSize disagree by
   *  fractional pixels (especially at non-integer DPR); trusting both rewrites the total on any
   *  1px viewport change and the scrollbar jumps.
   */
  const rowHeight = (row: HTMLElement) => row.offsetHeight;

  /** Push the measured ordinary-row median onto rows that have never been mounted.
   *  Call only once the window's real geometry is in — placeholder heights (images still
   *  decoding, virtual Markdown still estimating) would otherwise lock the scrollbar.
   */
  function syncEstimate(): boolean {
    if (!(viewHeight > 0) || windowLoading()) return false;
    const median = heights.sampleMedian(viewHeight * 4);
    if (median == null) return false;
    const currentTop = host.scrollTop;
    const index = props.positions && !keepBottom && heights.length ? at(currentTop + 32) : -1;
    const inset = index >= 0 ? currentTop - offset(index) : 0;
    if (!heights.reestimate(median)) return false;
    if (index >= 0 && !readingAnchor) readingAnchor = { index, inset, top: currentTop, explicit: true };
    return true;
  }

  function syncInFlightUserScroll() {
    if (!host || jump !== null || detailAnchor || match?.pending) return;
    const top = host.scrollTop;
    const movedUp = top < lastTop - 0.5 && (expectedTop === undefined || top < expectedTop - 0.5);
    const anchorMovedDown = !keepBottom
      && readingAnchor !== null && !readingAnchor.explicit && top > readingAnchor.top + 0.5;
    const movedDown = !keepBottom
      && top > lastTop + 0.5 && (expectedTop === undefined || Math.abs(top - expectedTop) > 0.5);
    if (!movedUp && !anchorMovedDown && !movedDown) return;
    const sh = host.scrollHeight;
    const ch = host.clientHeight;
    const max = Math.max(0, sh - ch);
    if (movedUp) {
      if (sh < lastScrollHeight || ch > lastClientHeight) return;
      if (isDownWheelBottomClamp(top, lastTop, max)) {
        expectedTop = undefined;
        recordCompositorBottom(top, sh, ch);
        lastTop = top;
        lastScrollHeight = sh;
        lastClientHeight = ch;
        lastReportedTop = top;
        props.onScroll?.(top, max, false);
        return;
      }
      expectedTop = undefined;
      lastUserDirection = -1;
      setKeepBottom(false);
      if (readingAnchor && !readingAnchor.explicit) readingAnchor = null;
      lastTop = top;
      lastScrollHeight = sh;
      lastClientHeight = ch;
      lastReportedTop = top;
      props.onScroll?.(top, max, true);
      return;
    }
    expectedTop = undefined;
    lastUserDirection = 1;
    const prevTop = readingAnchor && !readingAnchor.explicit ? Math.min(lastTop, readingAnchor.top) : lastTop;
    if (readingAnchor && !readingAnchor.explicit) readingAnchor = null;
    const nextKeep = resolveUserScrollStick(prevTop, top, max, keepBottom);
    if (nextKeep && !keepBottom) bottomDirty = false;
    setKeepBottom(nextKeep);
    lastTop = top;
    lastScrollHeight = sh;
    lastClientHeight = ch;
    lastReportedTop = top;
    if (prevTop !== top) props.onScroll?.(prevTop, max, false);
    props.onScroll?.(top, max, true);
  }

  function commitPendingMeasurements(): boolean {
    let changed = false;
    // ResizeObserver supplies measured sizes. Newly mounted or toggled rows need
    // a pre-paint measurement; ordinary scrolling never remeasures them.
    for (const index of unmeasured) {
      const row = rows.get(index);
      if (row && !measurements.has(index)) measurements.set(index, rowHeight(row));
    }
    unmeasured.clear();
    for (const [index, height] of measurements) if (height > 0 && rows.has(index)) {
      changed = heights.set(index, height) || changed;
    }
    measurements.clear();
    if (changed) {
      if (space) space.style.height = `${heights.total + TOP + BOTTOM}px`;
      flush(() => setRevision(value => value + 1));
    }
    return changed;
  }

  function layout() {
    frame = 0;
    if (disposed || !host) return;
    syncInFlightUserScroll();
    const prevTop = host.scrollTop;
    const prevSh = lastScrollHeight;
    const anchor = readingAnchor?.index ?? at(prevTop + 32);
    const anchorOffset = readingAnchor?.inset ?? prevTop - offset(anchor);
    const hadAnchor = readingAnchor !== null;
    // When a tool's body above the reading block grows inside one tall turn,
    // its row offset stays unchanged. Reconcile that row's visible virtual
    // Markdown anchor in this layout pass, instead of one stream/IO tick later.
    const previousAnchorHeight = heights.length ? heights.get(anchor) : 0;
    const explicitReadingAnchor = readingAnchor?.explicit || jump !== null || !!detailAnchor || !!match?.pending;
    const changed = commitPendingMeasurements();
    if (jump !== null) {
      setTop(offset(jump) - 20);
      if (rows.has(jump)) jump = null;
    } else if (detailAnchor?.element.isConnected) {
      setTop(host.scrollTop + detailAnchor.element.getBoundingClientRect().top - host.getBoundingClientRect().top - detailAnchor.offset);
      detailAnchor = null;
    } else if (keepBottom) {
      pinToBottom(changed || bottomDirty);
      bottomDirty = false;
      if (host.scrollTop !== prevTop) expectedTop = lastTop = host.scrollTop;
    } else if (changed || hadAnchor) {
      const sh = host.scrollHeight;
      const ch = host.clientHeight;
      const max = Math.max(0, sh - ch);
      if (lastUserDirection >= 0 && changed && sh < prevSh && prevTop >= max - 2 && max - host.scrollTop <= 2) {
        setKeepBottom(true);
        bottomDirty = false;
        pinToBottom(false);
        if (host.scrollTop !== prevTop) expectedTop = lastTop = host.scrollTop;
        lastReportedTop = host.scrollTop;
        props.onScroll?.(host.scrollTop, max, false);
        props.onScroll?.(host.scrollTop, max, true);
      } else {
        setTop(offset(anchor) + Math.min(anchorOffset, heights.get(anchor) - 1));
        if (host.scrollTop !== prevTop) expectedTop = lastTop = host.scrollTop;
      }
    }
    if (changed && !keepBottom && jump === null && !detailAnchor && !match?.pending &&
        !explicitReadingAnchor && heights.length && heights.get(anchor) !== previousAnchorHeight) {
      const row = rows.get(anchor);
      if (row) {
        const y = host.getBoundingClientRect().top + 32;
        // At most one reading Markdown block; don't walk its chunks/paragraphs
        // or inspect DOM on ordinary native scroll events.
        for (const markdown of row.querySelectorAll<HTMLElement>("[data-markdown-virtual]")) {
          const rect = markdown.getBoundingClientRect();
          if (rect.top <= y && rect.bottom > y) {
            markdown.dispatchEvent(new Event("markdown-reconcile-reading-anchor"));
            break;
          }
        }
      }
    }
    readingAnchor = null;
    markMatch();
    updateWindow(host.scrollTop);
    if (
      Math.abs(host.scrollTop - lastTop) <= 0.01 &&
      (changed || expectedTop !== undefined || Math.abs(host.scrollTop - lastReportedTop) > 0.01)
    ) {
      lastReportedTop = host.scrollTop;
      props.onScroll?.(host.scrollTop, maxScroll(), false);
    }
    if (props.groups.length) traceThreadSwitchLayoutDone(props.threadId, props.groups.length);
    gateCheck?.();
    // Row counts don't indicate how much the reader can see: almost all of a
    // raw page can be status events that have no standalone chat UI. Ask for
    // context only after actual layout, never for a hidden pane or a full view.
    if (props.onSparseTail && keepBottom && !props.loading && !props.preview && !windowLoading()
      && props.historyPager && host.clientHeight > 0 && heights.total > 0 && heights.total < host.clientHeight / 2
      && !unmeasured.size && props.groups.length && !props.groups.some(group => group.user)) props.onSparseTail();
  }

  function schedule() {
    if (!frame && !disposed) frame = requestAnimationFrame(layout);
  }

  function notifyGate() {
    queueMicrotask(() => {
      if (disposed) return;
      flush();
      gateCheck?.();
    });
  }

  function initialLayout() {
    if (firstLayoutQueued) return;
    firstLayoutQueued = true;
    const generation = ++imageGeneration;
    clearTimeout(imageTimeout);
    gateCheck = null;
    setWindowLoading(false);
    queueMicrotask(() => {
      firstLayoutQueued = false;
      if (disposed || generation !== imageGeneration) return;
      cancelAnimationFrame(frame);
      // Solid 2 batches DOM updates: mount rows before measuring and capturing the image gate.
      flush();
      flush(layout);
      let passes = 0;
      while (unmeasured.size && passes++ < 4) flush(layout);
      // Cold images and history still hydrating must contribute their real content before the first
      // content frame; otherwise a switch paints placeholders, then jumps. Only this initial window is
      // awaited (later rows never extend it), and a failed/slow load cannot block a session indefinitely.
      const gated = [...rows.values()];
      const decoding = new WeakSet<HTMLImageElement>();
      const waiting = () => {
        const live = gated.filter(row => row.isConnected);
        const images = live.flatMap(row => [...row.querySelectorAll("img")]).filter(image => !image.complete);
        for (const image of images) {
          if (decoding.has(image)) continue;
          decoding.add(image);
          image.loading = "eager";
          void image.decode().catch(() => {}).then(() => gateCheck?.());
        }
        return images.length > 0 || live.some(row => row.querySelector('[data-history-loading][aria-busy="true"]'));
      };
      const hasVirtualMarkdown = () => gated.some(row => row.isConnected && row.querySelector('[data-markdown-virtual]'));
      const hasUnmountedVisibleChunk = () => {
        const rootRect = host.getBoundingClientRect();
        for (const row of gated) {
          if (!row.isConnected) continue;
          for (const seg of row.querySelectorAll<HTMLElement>("[data-markdown-virtual] .md-seg")) {
            if (seg.dataset.markdownMounted === "true") continue;
            const rect = seg.getBoundingClientRect();
            if (rect.bottom > rootRect.top && rect.top < rootRect.bottom) return true;
          }
        }
        return false;
      };
      if (!waiting() && !hasVirtualMarkdown()) {
        // Nothing left to settle: the measurement just taken is final, so the offscreen estimate can lock now.
        if (syncEstimate()) {
          bottomDirty = true;
          flush(() => setRevision(value => value + 1));
          layout();
        }
        return;
      }
      setWindowLoading(true);
      let finished = false, settleFrame = 0, settlePasses = 0, stableFrames = 0, previousHeight = -1, previousTop = -1;
      const finish = () => {
        if (finished || disposed || generation !== imageGeneration) return;
        finished = true;
        gateCheck = null;
        clearTimeout(imageTimeout);
        cancelAnimationFrame(settleFrame);
        cancelAnimationFrame(frame);
        // decode resolves before ResizeObserver's delivery. Measure just this
        // initial window once so its first visible frame has final sizes.
        for (const index of rows.keys()) { unmeasured.add(index); measurements.delete(index); }
        bottomDirty = true;
        layout();
        setWindowLoading(false);
        // 占位高度已经换成实测。这时才把普通行的中位高铺到没挂载的行上，滚动条首次露出就是终态。
        if (syncEstimate()) {
          bottomDirty = true;
          flush(() => setRevision(value => value + 1));
          layout();
        }
      };
      const settleMarkdown = () => {
        settleFrame = 0;
        if (finished || disposed || generation !== imageGeneration) return;
        cancelAnimationFrame(frame);
        for (const index of rows.keys()) { unmeasured.add(index); measurements.delete(index); }
        bottomDirty = true;
        layout();
        const top = host.scrollTop, height = heights.total;
        stableFrames = top === previousTop && height === previousHeight ? stableFrames + 1 : 0;
        previousTop = top;
        previousHeight = height;
        settlePasses++;
        const ready = !waiting() && !hasUnmountedVisibleChunk()
          && (stableFrames >= 2 || (props.running && settlePasses >= 2));
        if (ready) finish();
        else if (!waiting() && hasVirtualMarkdown() && !settleFrame) {
          settleFrame = requestAnimationFrame(settleMarkdown);
        }
      };
      // Virtual Markdown replaces estimates after IntersectionObserver delivery; wait for
      // two unchanged frames (or mounted visible chunks while actively streaming) before revealing.
      gateCheck = () => {
        if (generation !== imageGeneration || waiting()) { stableFrames = 0; settlePasses = 0; return; }
        if (!hasVirtualMarkdown()) finish();
        else if (!settleFrame) settleFrame = requestAnimationFrame(settleMarkdown);
      };
      imageTimeout = setTimeout(finish, 2_000);
      gateCheck();
    });
  }

  function releaseSearch() {
    if (match) match.pending = false;
    if (!searchPinned) return;
    searchPinned = false;
    for (const virtual of host.querySelectorAll("[data-markdown-virtual]")) {
      virtual.dispatchEvent(new CustomEvent("markdown-reveal", { detail: { query: "" } }));
    }
  }

  function scrollToGroup(index: number) {
    flush();
    if (!Number.isInteger(index) || !props.groups[index]) return;
    releaseSearch();
    lastDownWheelAt = 0;
    lastUserDirection = -1;
    setKeepBottom(false);
    detailAnchor = readingAnchor = null;
    jump = index;
    setTop(offset(index) - 20);
    updateWindow(host.scrollTop);
    schedule();
  }

  function revealMatch(itemId: number, query: string) {
    flush();
    const index = props.groups.findIndex(g => g.user?.id === itemId || g.body.some(it => it.id === itemId));
    const group = props.groups[index];
    if (!group || !query) return;
    const q = query.toLowerCase();
    if (group.user?.id === itemId) {
      const typed = promptDisplayOf(group.user.text);
      if (typed !== undefined && !typed.toLowerCase().includes(q)) toggleExpanded(`user-sys-${itemId}`, true, props.threadId);
      if (group.user.text.length > 4000) toggleExpanded(`user-text-${itemId}`, true, props.threadId);
    } else {
      const { process } = splitTurnBody(group.body, !!group.turn);
      if (group.turn && process.some(it => it.id === itemId)) toggleExpanded(`turn-${group.turn.id}`, true, props.threadId);
      const segmentPools = typeof group.preAskBodyCount === "number"
        ? [
            splitTurnBody(group.body.slice(0, group.preAskBodyCount), true).process,
            splitTurnBody(group.body.slice(group.preAskBodyCount), !!group.turn).process,
          ]
        : [process];
      for (const pool of segmentPools) {
        for (const segment of processSegments(pool)) {
          if (segment.type === "process" && segment.items.some(it => it.id === itemId)) {
            toggleExpanded(`process-${segment.id}`, true, props.threadId);
          }
        }
      }
      const item = group.body.find(it => it.id === itemId);
      if (item?.type === "tool" || item?.type === "thought") toggleExpanded(`${item.type}-${itemId}`, true, props.threadId);
      if (item?.type === "assistant" && printedToolProjection(item)?.raw.toLowerCase().includes(q)) {
        toggleExpanded(`printed-tool-${itemId}`, true, props.threadId);
      }
      if (item?.type === "thought" && thoughtPrintedProjection(item)?.raw.toLowerCase().includes(q)) {
        toggleExpanded(`printed-thought-${itemId}`, true, props.threadId);
      }
    }
    markedElement = null;
    scrollToGroup(index);
    match = { itemId, query, pending: true };
  }

  function onScroll() {
    const top = host.scrollTop;
    const sh = host.scrollHeight;
    const ch = host.clientHeight;
    const max = Math.max(0, sh - ch);
    const prevTop = lastTop;
    // Content shrinking or viewport growing clamps scrollTop to the new max;
    // that is browser boundary clamping, not a user upward scroll.
    const unchanged = Math.abs(top - prevTop) <= 0.01;
    const shrunkOrWidened = sh < lastScrollHeight || ch > lastClientHeight;
    const downWheelClamped = isDownWheelBottomClamp(top, prevTop, max);
    const clamped =
      downWheelClamped
      || (shrunkOrWidened
        && ((expectedTop !== undefined && top < expectedTop) || top < prevTop)
        && max - top <= 2);
    const user = !unchanged && !clamped && (expectedTop === undefined || Math.abs(top - expectedTop) > 0.5);
    expectedTop = undefined;
    // Programmatic writes already notified/scheduled their own pass. Native echo
    // must not duplicate that work (keyboard scrolling also gets this event).
    if (!user) {
      if (downWheelClamped) recordCompositorBottom(top, sh, ch);
      const landedAtBottom = clamped && !keepBottom && lastUserDirection >= 0 && prevTop >= max - 2;
      if (landedAtBottom) setKeepBottom(true);
      lastTop = top;
      lastScrollHeight = sh;
      lastClientHeight = ch;
      if (landedAtBottom) {
        lastReportedTop = top;
        props.onScroll?.(top, max, false);
        props.onScroll?.(top, max, true);
      } else if (clamped || Math.abs(top - lastReportedTop) > 0.01) {
        lastReportedTop = top;
        props.onScroll?.(top, max, false);
      }
      return;
    }
    bottomDirty = false;
    if (top < prevTop - 0.01) lastUserDirection = -1;
    else if (top > prevTop + 0.01) lastUserDirection = 1;
    setKeepBottom(resolveUserScrollStick(prevTop, top, max, keepBottom));
    jump = null;
    detailAnchor = readingAnchor = null;
    releaseSearch();
    lastTop = top;
    lastScrollHeight = sh;
    lastClientHeight = ch;
    lastReportedTop = top;
    props.onScroll?.(top, max, user);
    // Coalesce native/keyboard events without mounting DOM in the event handler.
    // Refill before paint, not a frame later: fast wheels can cross the overscan.
    if (!windowQueued) {
      windowQueued = true;
      queueMicrotask(() => {
        windowQueued = false;
        if (!disposed) updateWindow(host.scrollTop);
      });
    }
    if (unmeasured.size || measurements.size || match) schedule();
  }

  function browseDetail(event: MouseEvent) {
    const button = (event.target as Element).closest<HTMLElement>("button[aria-expanded]");
    if (!button) return;
    if (!keepBottom) {
      lastUserDirection = -1;
      detailAnchor = { element: button, offset: button.getBoundingClientRect().top - host.getBoundingClientRect().top };
      props.onBrowseDetail?.();
    }
    // Measure after the click's DOM update, not one frame after ResizeObserver reports it.
    const index = rowIndex(button);
    if (index !== null) {
      unmeasured.add(index);
      measurements.delete(index);
    }
    schedule();
  }

  const rowIndex = (node: Node | null) => {
    const element = node instanceof Element ? node : node?.parentElement;
    const value = element?.closest<HTMLElement>("[data-group-index]")?.dataset.groupIndex;
    return value === undefined ? null : Number(value);
  };

  const groupId = (group?: Group) => group?.user?.id ?? group?.body[0]?.id ?? group?.turn?.id;
  const sameGroupContent = (a: Group, b: Group): boolean => {
    if (a.preAskBodyCount !== b.preAskBodyCount) return false;
    if (a.user?.id !== b.user?.id || a.user?.text !== b.user?.text
      || (a.user?.images?.length ?? 0) !== (b.user?.images?.length ?? 0)) return false;
    if (a.turn?.id !== b.turn?.id || a.turn?.actualModel !== b.turn?.actualModel
      || a.turn?.stopReason !== b.turn?.stopReason) return false;
    if (a.body.length !== b.body.length) return false;
    for (let i = 0; i < a.body.length; i++) {
      const x = a.body[i], y = b.body[i];
      if (x === y) continue;
      if (x.id !== y.id || x.type !== y.type || !!x.deferred !== !!y.deferred) return false;
      if ("text" in x && "text" in y && x.text !== y.text) return false;
      if (x.type === "tool" && y.type === "tool" && (x.status !== y.status || x.title !== y.title)) return false;
    }
    return true;
  };
  const rememberPosition = () => {
    const positions = props.positions;
    if (!positions || !threadId || !previous.length || props.preview) return;
    positions.delete(threadId);
    if (keepBottom) return;
    const index = at(lastTop + 32);
    const itemId = groupId(previous[index]);
    if (itemId == null) return;
    positions.set(threadId, { index, itemId, inset: lastTop - offset(index), historyRevision });
    if (positions.size > 64) positions.delete(positions.keys().next().value!);
  };

  createEffect(() => [props.groups, props.threadId, props.historyRevision] as const, ([groups, id, sourceRevision]) => {
    const handoff = !!id && !!threadId && optimisticHandoffs.get(id) === threadId;
    // Truncating/recreating a timeline can reuse every numeric item ID. Its prior reading
    // offset, row heights and selection belong to the old generation, not these new rows.
    const replaced = !!id && id === threadId && historyRevision !== undefined &&
      sourceRevision !== undefined && historyRevision !== sourceRevision;
    const switched = (id !== threadId && !handoff) || replaced;
    const firstContent = switched || (!previous.length && groups.length > 0);
    const prevTotal = heights.total;
    if (switched) {
      if (replaced) { props.positions?.delete(id!); props.onDropReadingAnchor?.(); }
      else rememberPosition();
      heights.reset(groups.length, 240);
      measurements.clear();
      unmeasured.clear();
      windowStart = windowEnd = 0;
      pinsChanged = true;
      setKeepBottom(true);
      lastUserDirection = 0;
      lastDownWheelAt = 0;
      bottomDirty = true;
      bottomTop = bottomScrollHeight = bottomClientHeight = bottomViewportCss = -1;
      bottomDpr = 0;
      lastReportedTop = -1;
      jump = focused = null;
      selected = detailAnchor = readingAnchor = match = null;
      highlight?.delete("transcript-search");
      previous = [];
      setSession({});
      setVisible([]);
    } else {
      if (host) syncInFlightUserScroll();
      if (host && !keepBottom && !readingAnchor && heights.length) {
        const currentTop = host.scrollTop;
        const index = at(currentTop + 32);
        readingAnchor = { index, inset: currentTop - offset(index), top: currentTop };
      }
      const prepended = !props.preview && previous.length && groups.length > previous.length
        && groupId(previous[0]) !== groupId(groups[0]);
      if (prepended && readingAnchor) {
        const stable = groupId(previous[readingAnchor.index]);
        const index = groups.findIndex(group => stable != null &&
          (groupId(group) === stable || group.body.some(item => item.id === stable) || group.turn?.id === stable));
        if (index >= 0) {
          const oldSizes = new Map(previous.map((group,i) => [groupId(group), {group,height:heights.get(i)}]));
          heights.reset(groups.length);
          for (let i = 0; i < groups.length; i++) {
            const saved = oldSizes.get(groupId(groups[i]));
            if (saved && saved.group.user?.id === groups[i].user?.id && saved.group.body.length === groups[i].body.length) {
              heights.set(i,saved.height);
            }
          }
          readingAnchor = { index, inset: readingAnchor.inset, top: host ? host.scrollTop : readingAnchor.top, explicit: true };
          jump = detailAnchor = null;
          measurements.clear();
          for (const mounted of rows.keys()) unmeasured.add(mounted);
        }
      }
      heights.resize(groups.length);
      for (let i = 0; i < groups.length && !prepended; i++) {
        const old = previous[i], next = groups[i];
        // Keep an unmounted growing turn's measured height; mounted rows re-measure on content change,
        // while replacing history/preview invalidates only changed offscreen rows.
        if (old && old !== next && !sameGroupContent(old, next)) {
          if (rows.has(i)) unmeasured.add(i);
          else if (old.user?.id !== next.user?.id || old.turn || next.turn) heights.invalidate(i);
        }
      }
      if (heights.total !== prevTotal) bottomDirty = true;
    }
    const totalChanged = heights.total !== prevTotal;
    previous = groups;
    threadId = id;
    historyRevision = sourceRevision;
    setRevision(value => value + 1);
    untrack(() => {
      if (host) {
        // Sync space height before pinToBottom so cold/cross-size switches target the real tail
        // instead of mounting rows 0..7 at scrollTop=0 and triggering wasted history IPCs.
        if (space) space.style.height = `${heights.total + TOP + BOTTOM}px`;
        const candidate = firstContent && id && groups.length && !props.preview && props.positions?.get(id);
        const saved = candidate && candidate.historyRevision === sourceRevision ? candidate : undefined;
        if (candidate && !saved) { props.positions?.delete(id!); props.onDropReadingAnchor?.(); }
        // Paging changes the numerical row index and can prepend the missing user to
        // a previously clipped turn. Restore by event identity, not the stale index.
        const savedIndex = saved ? groupId(groups[saved.index]) === saved.itemId ? saved.index :
          groups.findIndex(g => g.user?.id === saved.itemId || g.turn?.id === saved.itemId || g.body.some(it => it.id === saved.itemId)) : -1;
        if (saved && savedIndex >= 0) {
          setKeepBottom(false);
          lastUserDirection = -1;
          const targetTop = offset(savedIndex) + saved.inset;
          setTop(targetTop);
          readingAnchor = { index: savedIndex, inset: saved.inset, top: host.scrollTop, explicit: true };
        }
        // Only force-pin synchronously when switching/loading first content or when known height
        // already changed; in-place streaming updates wait for RO/layout to measure the real new height
        // instead of writing a redundant scrollTop against the unchanged pre-measure scrollHeight.
        if (keepBottom) {
          if (firstContent || totalChanged) pinToBottom(true);
        } else if (readingAnchor) {
          setTop(offset(readingAnchor.index) + readingAnchor.inset);
          readingAnchor.top = host.scrollTop;
        }
        updateWindow(host.scrollTop, firstContent);
        const pending = match;
        if (pending?.pending) queueMicrotask(() => {
          if (!disposed && match === pending && pending.pending) revealMatch(pending.itemId, pending.query);
        });
      }
      if (firstContent) initialLayout();
      else schedule();
    });
  });

  onSettled(() => {
    observer = new ResizeObserver(entries => {
      let viewportChanged = false;
      let hostResized = false;
      for (const entry of entries) {
        const index = rowIndices.get(entry.target);
        if (index !== undefined) {
          const height = rowHeight(entry.target as HTMLElement);
          // Ignore subpixel noise. A 1px viewport change (composer focus) must not rewrite the total.
          if (height > 0 && height !== heights.get(index)) measurements.set(index, height);
          unmeasured.delete(index);
        } else if (entry.target === host) {
          hostResized = true;
          const next = host.clientHeight;
          const nextFloat = entry.contentRect.height;
          viewportChanged = next !== viewHeight;
          const floatChanged = Math.abs(nextFloat - viewFloatHeight) > 0.01;
          viewHeight = next;
          viewFloatHeight = nextFloat;
          if (viewportChanged || floatChanged) {
            bottomTop = -1;
            bottomViewportCss = -1;
          }
          if (viewportChanged) bottomDirty = true;
          const gutter = `${host.offsetWidth - host.clientWidth}px`;
          if (host.style.getPropertyValue("--transcript-gutter") !== gutter) host.style.setProperty("--transcript-gutter", gutter);
        }
      }
      // 手机切到另一分屏时隐藏列的宽高都变为 0，不能用零高覆写已测量的历史轮次。
      // 只在 host 尺寸变化（含滚动条或容器断点变化）时检查 space.clientWidth，不把 space 挂进
      // 同一个 ResizeObserver，避免行高变化调用 layout() 改写 space.style.height 反复触发 RO loop。
      if (hostResized && space.clientWidth > 0 && Math.abs(width - space.clientWidth) >= 1) {
        const anchor = at(host.scrollTop + 32);
        const inset = host.scrollTop - offset(anchor);
        width = space.clientWidth;
        // 宽度变化会重排换行。已挂载的行按新宽度重测，没挂载的行用新的普通行中位高重估，
        // 避免滚动条停在旧宽度的总高度上。
        let resized = false;
        for (const [index, row] of rows) resized = heights.set(index, measurements.get(index) ?? rowHeight(row)) || resized;
        measurements.clear();
        unmeasured.clear();
        resized = syncEstimate() || resized;
        if (resized) flush(() => setRevision(value => value + 1));
        if (!keepBottom) setTop(offset(anchor) + Math.min(inset, heights.get(anchor) - 1));
        viewportChanged = true;
        bottomDirty = true;
      }
      // 只变视口高度（输入框 focus 涨 1px）时不强制重开窗口：滞回足够覆盖，
      // 强制重开会多挂一行、把估算换成实测，滚动条和上方文字跟着跳。
      if (viewportChanged || measurements.size) {
        // 钉底或已挂载行实测高度变化时必须在本帧内改完位置和滚动锚点：推到下一帧会让最新一行
        // 先落到折口下面或短暂与相邻行重叠/错位，下一帧再拽回，表现为上下闪烁或抽搐。
        // RO 在布局后、绘制前触发，直接跑一次 layout 就能赶上同一次绘制。
        if (keepBottom || measurements.size) { cancelAnimationFrame(frame); layout(); }
        else schedule();
      }
    });
    host.style.setProperty("--transcript-gutter", `${host.offsetWidth - host.clientWidth}px`);
    width = space.clientWidth;
    viewHeight = host.clientHeight;
    viewFloatHeight = host.getBoundingClientRect().height;
    lastScrollHeight = host.scrollHeight;
    lastClientHeight = host.clientHeight;
    observer.observe(host);
    for (const row of rows.values()) observer.observe(row);
    const hasOffscreenIndex = (index: number | null) =>
      index !== null && (index < windowStart || index >= windowEnd);
    const hasOffscreenSelection = (range: [number, number] | null) =>
      range !== null && (range[0] < windowStart || range[1] >= windowEnd);
    const selectionChanged = () => {
      const selection = window.getSelection();
      const a = rowIndex(selection?.anchorNode ?? null), b = rowIndex(selection?.focusNode ?? null);
      const next: [number, number] | null =
        selection && !selection.isCollapsed && a !== null && b !== null
          ? [Math.min(a, b), Math.max(a, b)]
          : null;
      if (
        next === selected ||
        (next !== null && selected !== null && next[0] === selected[0] && next[1] === selected[1])
      ) {
        return;
      }
      const prev = selected;
      selected = next;
      // 仅当选区钉住或释放窗口外的行时才重算 pin，避免输入框聚焦/键入触发 selectionchange 引起滚动条抖动。
      if (!hasOffscreenSelection(prev) && !hasOffscreenSelection(next)) return;
      pinsChanged = true;
      schedule();
    };
    const focusChanged = () => {
      const next = host.contains(document.activeElement) ? rowIndex(document.activeElement) : null;
      if (next === focused) return;
      const prev = focused;
      focused = next;
      // 焦点在已挂载窗口内与输入框之间切换时不重开窗口，避免顺带挂载未测量行引起滚动条微动。
      if (!hasOffscreenIndex(prev) && !hasOffscreenIndex(next)) return;
      pinsChanged = true;
      schedule();
    };
    const markdownAnchor = (event: Event) => {
      const delta = (event as CustomEvent<{ delta: number }>).detail?.delta;
      event.preventDefault();
      syncInFlightUserScroll();
      const idx = rowIndex(event.target as Node | null);
      if (jump === null && !match?.pending) {
        const prevTop = host.scrollTop;
        let heightChanged = false;
        if (idx !== null) {
          const row = rows.get(idx);
          const nextHeight = row ? rowHeight(row) : 0;
          if (nextHeight > 0) heightChanged = heights.set(idx, nextHeight);
          unmeasured.delete(idx);
          measurements.delete(idx);
          if (heightChanged) {
            if (space) space.style.height = `${heights.total + TOP + BOTTOM}px`;
            setRevision(value => value + 1);
          }
        }
        if (keepBottom) {
          if (heightChanged) bottomDirty = true;
          pinToBottom(heightChanged || bottomDirty);
          bottomDirty = false;
          if (host.scrollTop !== prevTop) {
            expectedTop = lastTop = lastReportedTop = host.scrollTop;
            props.onScroll?.(host.scrollTop, maxScroll(), false);
          }
        } else if (Number.isFinite(delta)) {
          setTop(host.scrollTop + delta);
          if (host.scrollTop !== prevTop) {
            expectedTop = lastTop = lastReportedTop = host.scrollTop;
            props.onScroll?.(host.scrollTop, maxScroll(), false);
          }
          readingAnchor = detailAnchor = null;
        }
      }
      schedule();
    };
    const clearDownWheel = () => { lastDownWheelAt = 0; };
    const nestedScrollConsumesWheel = (target: EventTarget | null, deltaY: number): boolean => {
      let el = target instanceof Element ? target : target instanceof Node ? target.parentElement : null;
      while (el && el !== host) {
        if (el instanceof HTMLElement && el.clientHeight > 0 && el.scrollHeight > el.clientHeight + 1) {
          const style = getComputedStyle(el);
          if (/(?:auto|scroll|overlay)/.test(style.overflowY)) {
            const canScroll = deltaY < 0
              ? el.scrollTop > 0.5
              : el.scrollHeight - el.clientHeight - el.scrollTop > 0.5;
            if (canScroll || style.overscrollBehaviorY === "contain" || style.overscrollBehaviorY === "none") {
              return true;
            }
          }
        }
        el = el.parentElement;
      }
      return false;
    };
    const wheel = (event: WheelEvent) => {
      if (event.defaultPrevented || event.ctrlKey || event.metaKey) return;
      if ((event.shiftKey && event.deltaX === 0) || Math.abs(event.deltaX) > Math.abs(event.deltaY) || event.deltaY === 0) return;
      if (nestedScrollConsumesWheel(event.target, event.deltaY)) return;
      syncInFlightUserScroll();
      if (event.deltaY < 0) {
        lastDownWheelAt = 0;
        expectedTop = undefined;
        lastUserDirection = -1;
        setKeepBottom(false);
        if (host.scrollTop > lastTop) {
          lastTop = lastReportedTop = host.scrollTop;
          const sh = host.scrollHeight, ch = host.clientHeight;
          props.onScroll?.(host.scrollTop, Math.max(0, sh - ch), false);
        }
        props.onBrowseDetail?.();
        return;
      }
      lastDownWheelAt = performance.now();
      lastUserDirection = 1;
      if (keepBottom) {
        if (event.cancelable) event.preventDefault();
        return;
      }
      const sh = host.scrollHeight, ch = host.clientHeight;
      const max = Math.max(0, sh - ch);
      if (max - host.scrollTop <= 2) {
        bottomDirty = false;
        setKeepBottom(true);
        lastTop = lastReportedTop = host.scrollTop;
        props.onScroll?.(host.scrollTop, max, false);
        props.onScroll?.(host.scrollTop, max, true);
        if (unmeasured.size || measurements.size || match) schedule();
      }
    };
    // Keep free-browsing wheel passive so compositor fast-path scrolling never blocks on
    // the main thread (see 92a5a09); only attach a cancelable listener while pinned to bottom.
    syncWheelListener = () => {
      host.removeEventListener("wheel", wheel);
      host.addEventListener("wheel", wheel, { passive: !keepBottom });
    };
    syncWheelListener();
    host.addEventListener("pointerdown", clearDownWheel, { passive: true });
    document.addEventListener("selectionchange", selectionChanged);
    document.addEventListener("focusin", focusChanged);
    host.addEventListener("click", browseDetail, true);
    host.addEventListener("markdown-anchor", markdownAnchor);
    props.ref?.({
      scrollToBottom() {
        flush();
        const prevTop = host.scrollTop;
        const alreadyPinned = keepBottom && jump === null && !detailAnchor && !readingAnchor && !searchPinned;
        setKeepBottom(true);
        lastUserDirection = 0;
        jump = null;
        detailAnchor = readingAnchor = null;
        releaseSearch();
        const tail = heights.length - 1;
        if (tail >= 0 && rows.has(tail)) unmeasured.add(tail);
        const changed = (unmeasured.size > 0 || measurements.size > 0) && commitPendingMeasurements();
        const sh = host.scrollHeight, ch = host.clientHeight;
        const max = Math.max(0, sh - ch);
        if (
          !changed &&
          alreadyPinned &&
          (isAtCachedBottom(host.scrollTop, sh, ch) ||
            (sh === lastScrollHeight && ch === lastClientHeight && max - host.scrollTop <= 2))
        ) {
          return;
        }
        bottomDirty = true;
        pinToBottom(true);
        bottomDirty = false;
        if (host.scrollTop !== prevTop) {
          expectedTop = lastTop = lastReportedTop = host.scrollTop;
          props.onScroll?.(host.scrollTop, maxScroll(), false);
        }
        updateWindow(host.scrollTop);
        if (unmeasured.size || measurements.size || match) schedule();
      },
      scrollToGroup,
      revealMatch,
      scrollBy(delta) {
        lastDownWheelAt = 0;
        const before = host.scrollTop;
        expectedTop = undefined;
        host.scrollTop += delta;
        onScroll();
        if (host.scrollTop !== before) expectedTop = host.scrollTop;
      },
      isAtBottom: () => maxScroll() - host.scrollTop <= 2,
      scrollTop: () => host.scrollTop,
      maxScrollTop: maxScroll,
      activeGroup: () => heights.length ? at(host.scrollTop + 32) : -1,
      hasFocusedInput() {
        const el = document.activeElement;
        return el instanceof HTMLElement && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT|BUTTON|A)$/.test(el.tagName)
          || (el !== host && host.contains(el) && el.tabIndex >= 0));
      },
    });
    updateWindow(host.scrollTop);
    initialLayout();
    return () => {
      document.removeEventListener("selectionchange", selectionChanged);
      document.removeEventListener("focusin", focusChanged);
      host.removeEventListener("click", browseDetail, true);
      syncWheelListener = undefined;
      host.removeEventListener("wheel", wheel);
      host.removeEventListener("pointerdown", clearDownWheel);
      host.removeEventListener("markdown-anchor", markdownAnchor);
    };
  });

  onCleanup(() => {
    rememberPosition();
    disposed = true;
    imageGeneration++;
    gateCheck = null;
    clearTimeout(imageTimeout);
    cancelAnimationFrame(frame);
    observer?.disconnect();
    highlight?.delete("transcript-search");
  });

  function Row(rowProps: { index: number }) {
    const rowThreadId = untrack(() => props.threadId);
    const loadItems = untrack(() => props.loadItems);
    // A switching row can see the next session's props before its old scope is disposed.
    const loadRowItems = loadItems && ((ids: number[]) => rowThreadId === props.threadId ? loadItems(ids) : Promise.resolve());
    let element!: HTMLDivElement;
    onSettled(() => {
      rows.set(rowProps.index, element);
      rowIndices.set(element, rowProps.index);
      unmeasured.add(rowProps.index);
      observer?.observe(element);
      // A row can be much shorter than its estimate. Settle new sizes before
      // paint so a fast cold scroll never shows holes or overlapping messages.
      if (!measureQueued) {
        measureQueued = true;
        queueMicrotask(() => {
          measureQueued = false;
          if (disposed) return;
          cancelAnimationFrame(frame);
          layout();
        });
      }
    });
    onCleanup(() => {
      rows.delete(rowProps.index);
      unmeasured.delete(rowProps.index);
      measurements.delete(rowProps.index);
      observer?.unobserve(element);
    });
    const rowGroup = createMemo(() => props.groups[rowProps.index]);
    const hasGroup = createMemo(() => !!rowGroup());
    // Instantiate extra slots once per mounted row so props.groups snapshot updates don't
    // tear down and remount interactive CLI ask cards or bottom pending bars on every push.
    const beforeConclusion = createMemo(() => {
      const render = props.renderTurnBeforeConclusion;
      if (!render || !hasGroup()) return undefined;
      return untrack(() => render(rowGroup()!, rowProps.index));
    });
    const extra = createMemo(() => {
      const render = props.renderTurnExtras;
      if (!render || !hasGroup()) return undefined;
      return untrack(() => render(rowGroup()!, rowProps.index));
    });
    return <div ref={element} class="html-transcript-row" data-group-index={rowProps.index}
      style={{ transform: `translateY(${(revision(), offset(rowProps.index))}px)` }}>
      <Show when={hasGroup()}>
        <HtmlTurn group={rowGroup()!} latest={rowProps.index === props.groups.length - 1} running={props.running} readOnly={props.readOnly}
          preview={props.preview} threadId={props.threadId} loadItems={loadRowItems}
          onHistoryLoadSettled={notifyGate}
          onReturnToCurrent={props.onReturnToCurrent}
          beforeConclusion={beforeConclusion()}
          extra={extra()}
          onBrowseDetail={() => { if (keepBottom) return; lastUserDirection = -1; setKeepBottom(false); props.onBrowseDetail?.(); schedule(); }} />
      </Show>
    </div>;
  }

  return <div ref={host} class="html-transcript" tabindex="0" role="region" aria-label="会话记录" onScroll={onScroll}>
    <Show when={windowLoading()}><div class="html-transcript-loading" role="status">正在加载会话…</div></Show>
    <div ref={space} class="html-transcript-space" aria-busy={windowLoading() ? "true" : "false"}
      style={{ height: `${(revision(), heights.total + TOP + BOTTOM)}px`, visibility: windowLoading() ? "hidden" : undefined }}>
      <Show when={props.historyPager}>{pager =>
        <button class="html-transcript-history-page" type="button" disabled={pager().busy} onClick={pager().load}>
          {pager().busy ? "正在加载更早记录…" : pager().failed ? "较早记录加载失败 · 重试" : "查看更早记录"}
        </button>
      }</Show>
      <Show when={props.groups.length} fallback={
        <div
          class="html-transcript-empty"
          role={!props.loading && props.loadError ? "alert" : "status"}
          aria-busy={props.loading ? "true" : "false"}
        >
          <Show when={!props.loading && props.loadError} fallback={props.loading ? "正在加载会话…" : props.emptyHint}>
            <span>加载会话失败：{props.loadError}</span>
            <Show when={props.onRetryLoad}>
              <button
                type="button"
                class="btn secondary small"
                style={{ "margin-left": "10px" }}
                onClick={() => props.onRetryLoad?.()}
              >
                重试
              </button>
            </Show>
          </Show>
        </div>
      }>
        <Show when={session()} keyed><For each={visible()}>{index => <Row index={index} />}</For></Show>
      </Show>
    </div>
  </div>;
}
