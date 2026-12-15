import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import ts from "typescript";

const js = ts.transpileModule(
  readFileSync(new URL("../src/paneLayoutStore.ts", import.meta.url), "utf8"),
  { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS } },
).outputText;
const mod = { exports: {} };
const requireStub = (id) => {
  if (id === "solid-js") {
    return {
      createSignal: (v) => {
        let cur = v;
        return [() => cur, (next) => { cur = typeof next === "function" ? next(cur) : next; return cur; }];
      },
    };
  }
  throw new Error(`Unexpected import: ${id}`);
};
new Function("exports", "module", "require", js)(mod.exports, mod, requireStub);
const {
  createInitialPaneState,
  splitColumnPure,
  moveTabToColumnPure,
  moveTabsBatchPure,
  closeColumnMergePure,
  resizeColumnPairPure,
  equalizeColumnsPure,
  canAddPaneColumn,
} = mod.exports;

test("splitting single column with multiple tabs moves target tab right and focuses new column", () => {
  const s0 = createInitialPaneState(["t1", "t2", "t3"], "t2", "t2");
  const s1 = splitColumnPure(s0, { anchorColumnId: "col-1", side: "right", moveTabId: "t2", hostWidthPx: 1200 });
  assert.ok(s1);
  assert.equal(s1.columns.length, 2);
  assert.deepEqual(s1.columns[0].tabIds, ["t1", "t3"]);
  assert.equal(s1.columns[0].activeTabId, "t3");
  assert.deepEqual(s1.columns[1].tabIds, ["t2"]);
  assert.equal(s1.columns[1].activeTabId, "t2");
  assert.equal(s1.focusedColumnId, s1.columns[1].id);
});

test("splitting single column with 1 tab is rejected (new session is always full-screen)", () => {
  const s0 = createInitialPaneState(["t1"], "t1", "t1");
  const s1 = splitColumnPure(s0, { anchorColumnId: "col-1", side: "right", moveTabId: "t1", hostWidthPx: 1200 });
  assert.equal(s1, null);
  const blank = splitColumnPure(s0, { anchorColumnId: "col-1", side: "right", hostWidthPx: 1200 });
  assert.equal(blank, null);
});

test("width guard blocks adding a column when resulting average width < 340px", () => {
  assert.equal(canAddPaneColumn(1, 600), false);
  assert.equal(canAddPaneColumn(1, 700), true);
  const s0 = createInitialPaneState(["t1", "t2"], "t1", "t1");
  const blocked = splitColumnPure(s0, { anchorColumnId: "col-1", side: "right", moveTabId: "t2", hostWidthPx: 600 });
  assert.equal(blocked, null);
});

test("moving last tab out of a secondary column auto-collapses the emptied column", () => {
  const s0 = createInitialPaneState(["t1", "t2"], "t1", "t1");
  const s1 = splitColumnPure(s0, { anchorColumnId: "col-1", side: "right", moveTabId: "t2", hostWidthPx: 1200 });
  assert.ok(s1);
  assert.equal(s1.columns.length, 2);
  const s2 = moveTabToColumnPure(s1, "t2", s1.columns[0].id);
  assert.ok(s2);
  assert.equal(s2.columns.length, 1);
  assert.deepEqual(s2.columns[0].tabIds, ["t1", "t2"]);
  assert.equal(s2.columns[0].activeTabId, "t2");
});

test("closing a split column merges all its tabs back into the left neighbor (or right for col 0)", () => {
  const s0 = createInitialPaneState(["t1", "t2", "t3"], "t1", "t1");
  const s1 = splitColumnPure(s0, { anchorColumnId: "col-1", side: "right", moveTabId: "t2", hostWidthPx: 1400 });
  const s2 = moveTabToColumnPure(s1, "t3", s1.columns[1].id);
  assert.equal(s2.columns.length, 2);
  assert.deepEqual(s2.columns[0].tabIds, ["t1"]);
  assert.deepEqual(s2.columns[1].tabIds, ["t2", "t3"]);

  const mergedRight = closeColumnMergePure(s2, s2.columns[1].id);
  assert.ok(mergedRight);
  assert.equal(mergedRight.columns.length, 1);
  assert.deepEqual(mergedRight.columns[0].tabIds, ["t1", "t2", "t3"]);
  assert.equal(mergedRight.focusedColumnId, mergedRight.columns[0].id);

  const mergedLeft = closeColumnMergePure(s2, s2.columns[0].id);
  assert.ok(mergedLeft);
  assert.equal(mergedLeft.columns.length, 1);
  assert.deepEqual(mergedLeft.columns[0].tabIds, ["t2", "t3", "t1"]);
});

test("batch moving a project group and resizing/equalizing adjacent columns", () => {
  const s0 = createInitialPaneState(["a1", "a2", "b1"], "a1", "a1");
  const s1 = moveTabsBatchPure(s0, ["a1", "a2"], "new-right", 1400);
  assert.ok(s1);
  assert.equal(s1.columns.length, 2);
  assert.deepEqual(s1.columns[0].tabIds, ["b1"]);
  assert.deepEqual(s1.columns[1].tabIds, ["a1", "a2"]);

  const resized = resizeColumnPairPure(s1, 0, 140, 1400);
  assert.ok(resized);
  assert.ok(resized.columns[0].size > resized.columns[1].size);

  const eq = equalizeColumnsPure(resized);
  assert.equal(eq.columns[0].size, 0.5);
  assert.equal(eq.columns[1].size, 0.5);
});
