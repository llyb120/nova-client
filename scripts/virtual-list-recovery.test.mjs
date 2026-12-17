import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";

const source = readFileSync(new URL("../src-tauri/src/browser/page_runtime.js", import.meta.url), "utf8");
const collectSource = source.slice(source.indexOf("  async function collectList("), source.indexOf("  async function evalCode("));

// Model the benchmark's virtualized DOM. Some scroll events never paint
// before the deadline, so the next refresh replaces the missing one.
async function collect(stalled, maxScrolls) {
  let first = 0;
  let tick = 0;
  const view = {
    clientHeight: 320, scrollHeight: 16000, scrollTop: 0,
    scrollBy({ top }) {
      this.scrollTop = Math.min(this.scrollHeight - this.clientHeight, this.scrollTop + top);
      if (!stalled.includes(++tick)) first = Math.max(0, Math.floor(this.scrollTop / 32) - 2);
    },
    querySelectorAll() {
      return Array.from({ length: Math.min(15, 500 - first) }, (_, i) => ({
        innerText: String(first + i + 1), querySelectorAll: () => [],
      }));
    },
  };
  const collectList = runInNewContext(collectSource + "\ncollectList", {
    nextFrame: async () => {}, keepAlive() {}, isIgnored: () => false, compact: text => text,
    clamp: (v, a, b) => Math.min(b, Math.max(a, v)), document: { querySelector: () => view },
    MutationObserver: class { observe() {} disconnect() {} },
    setTimeout: fn => setImmediate(fn), clearTimeout: clearImmediate,
  });
  return collectList({ containerSelector: "#viewport", maxItems: 500, maxScrolls });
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
