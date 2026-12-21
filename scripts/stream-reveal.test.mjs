import assert from "node:assert/strict";
import { test } from "node:test";
import { advanceStreamText, shouldSyncStream } from "../src/streamReveal.ts";

test("stream reveal clamps dynamic speed and carries fractional progress", () => {
  assert.deepEqual(advanceStreamText("ab", "abcdef", 0), { text: "ab", remainder: 0 });

  const slow = advanceStreamText("", "abcdef", 8);
  assert.equal(slow.text, "");
  assert(slow.remainder > 0);
  const accumulated = advanceStreamText(slow.text, "abcdef", 9, slow.remainder);
  assert.equal(accumulated.text, "a");

  assert.equal(advanceStreamText("ab", "abcdef", 220).text, "abcdef");
  assert.equal(advanceStreamText("old", "new", 16).text, "new");
  assert.equal(advanceStreamText("", "😀x", 17).text, "😀");
});

test("a large burst skips the prebuffer but a short one still animates", () => {
  assert.equal(shouldSyncStream(3000, 0), false);
  assert.equal(shouldSyncStream(3001, 0), true);
  const text = "🌟".repeat(1501);
  assert.deepEqual(advanceStreamText("", text, 0), { text, remainder: 0 });
});

test("a continuous sub-threshold backlog has a frame-time deadline", () => {
  assert.equal(shouldSyncStream(1000, 649), false);
  assert.equal(shouldSyncStream(1000, 650), true);
  assert.equal(shouldSyncStream(1, 9000), true); // resuming after suspended rAF
  assert.equal(shouldSyncStream(0, 9000), false);
});
