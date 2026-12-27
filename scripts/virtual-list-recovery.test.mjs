import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";

const source = readFileSync(new URL("../src-tauri/src/browser/page_runtime.js", import.meta.url), "utf8");
const collectSource = source.slice(source.indexOf("  async function collectList("), source.indexOf("  async function evalCode("));

// Model the benchmark's virtualized DOM. Some scroll events never paint
// before the deadline, so the next refresh replaces the missing one.
async function collect(stalled, maxScrolls, delayed = [], renderMs = null, staticRows = 0, footer = 0, maxItems = 500) {
  const rowHeight = staticRows ? 24 : 32;
  const bandHeight = (staticRows || 500) * rowHeight;
  let now = 0;
  let remaining = Infinity;
  const waits = [];
  let first = 0;
  let tick = 0;
  const rowBand = { getBoundingClientRect: () => ({ height: bandHeight, bottom: bandHeight - view.scrollTop }) };
  const view = {
    clientHeight: 320, scrollHeight: bandHeight + (staticRows ? 70 : footer), scrollTop: 0,
    ...((renderMs || staticRows) && { getBoundingClientRect: () => ({ top: 0 }) }),
    scrollBy({ top }) {
      this.scrollTop = Math.min(this.scrollHeight - this.clientHeight, this.scrollTop + top);
      ++tick;
      remaining = renderMs?.[tick] ?? (delayed.includes(tick) ? 450 : Infinity);
      if (!staticRows && !stalled.includes(tick) && !delayed.includes(tick) && !(tick in (renderMs || {}))) first = Math.max(0, Math.floor(this.scrollTop / 32) - 2);
    },
    querySelectorAll() {
      return Array.from({ length: staticRows || Math.min(15, 500 - first) }, (_, i) => ({
        innerText: String(first + i + 1), querySelectorAll: () => [],
        ...((renderMs || staticRows) && { parentElement: rowBand, getBoundingClientRect: () => ({ height: rowHeight, bottom: (first + i + 1) * rowHeight - view.scrollTop }) }),
      }));
    },
  };
  const collectList = runInNewContext(collectSource + "\ncollectList", {
    nextFrame: async () => {}, keepAlive() {}, isIgnored: () => false, compact: text => text,
    clamp: (v, a, b) => Math.min(b, Math.max(a, v)), document: { querySelector: () => view },
    Date: { now: () => now },
    MutationObserver: class { observe() {} disconnect() {} },
    // Advance the renderer clock without introducing timing-dependent test failures.
    setTimeout: (fn, delay) => setImmediate(() => {
      waits.push(delay);
      // With row geometry, count only the time until the visible render wakes the observer.
      now += renderMs ? Math.min(delay, remaining) : delay;
      remaining -= delay;
      if (remaining <= 0) {
        first = Math.max(0, Math.floor(view.scrollTop / 32) - 2);
        remaining = Infinity;
      }
      fn();
    }), clearTimeout: clearImmediate,
  });
  const result = await collectList({ containerSelector: "#viewport", maxItems, maxScrolls });
  return { ...result, waits };
}

test("virtual list preserves all rows across dropped refreshes without slowing normal scrolling", async () => {
  const expected = Array.from({ length: 500 }, (_, i) => String(i + 1));
  for (const stalls of [[], [46], [47], [4, 12, 23, 39, 46, 55]]) {
    const result = await collect(stalls);
    assert.deepEqual(Array.from(result.items, row => row.text), expected);
    if (!stalls.length) assert.equal(result.scrollsDone, 60);
  }
});

test("a stalled virtual list respects the scroll budget and stops on repeated empty responses", async () => {
  assert.equal((await collect([4], 4)).scrollsDone, 4);
  const stuck = await collect([1, 2]);
  assert.equal(stuck.totalCollected, 15);
  assert.equal(stuck.reachedEnd, false);
});

test("two consecutive late paints keep the second viewport until its rows arrive", async () => {
  const expected = Array.from({length: 500}, (_, i) => String(i + 1));
  for (const pair of [[25, 26], [31, 32]]) {
    const result = await collect([], undefined, pair);
    assert.deepEqual(Array.from(result.items, row => row.text), expected);
    assert.deepEqual(result.waits, [350, 350, 250]);
  }
});

test("unchanged viewports stop honestly and repeated late paints have a total grace budget", async () => {
  assert.deepEqual((await collect([])).waits, []);
  const stuck = await collect([1, 2]);
  assert.equal(stuck.reachedEnd, false);
  assert.equal(stuck.totalCollected, 15);
  assert.deepEqual(stuck.waits, [350, 350, 250]);
  const exhausted = await collect([], undefined, [1, 2, 8, 9, 15, 16, 22, 23, 29, 30]);
  assert.equal(exhausted.reachedEnd, false);
  assert.ok(exhausted.totalCollected < 500);
  assert.equal(exhausted.waits.filter(ms => ms === 250).length, 4);
});

test("late physical tail or consecutive unpainted visible windows do not lose rows", async () => {
  const expected = Array.from({ length: 500 }, (_, i) => String(i + 1));
  for (const schedule of [{ 60: 650 }, { 48: 810, 49: 810 }]) {
    const result = await collect([], undefined, [], schedule);
    assert.deepEqual(Array.from(result.items, row => row.text), expected);
    assert.equal(result.scrollsDone, 60);
  }
  const neverPainted = await collect([], undefined, [], { 60: Infinity });
  assert.equal(neverPainted.totalCollected, 496);
  assert.equal(neverPainted.reachedEnd, false, "scroll position alone must not prove the last rows rendered");
});

test("a fully rendered static list with a footer is not a missing virtual viewport", async () => {
  const result = await collect([], undefined, [], null, 16);
  assert.deepEqual(Array.from(result.items, row => row.text), Array.from({ length: 16 }, (_, i) => String(i + 1)));
  assert.equal(result.reachedEnd, true);
  assert.equal(result.scrollsDone, 1);
  assert.deepEqual(result.waits, [350], "no additional virtual-paint grace for static footer");
});

test("a footer outside a proven virtual row band does not contain missing rows", async () => {
  const result = await collect([], undefined, [], {}, 0, 70, 501);
  assert.deepEqual(Array.from(result.items, row => row.text), Array.from({ length: 500 }, (_, i) => String(i + 1)));
  assert.equal(result.reachedEnd, true);
  assert.deepEqual(result.waits, [350], "no additional virtual-paint grace after the row band ends");
});
