import assert from "node:assert/strict";
import { test } from "node:test";
import { readFileSync } from "node:fs";
import { transformSync } from "esbuild";

const source = readFileSync(new URL("../src/agyTerminalPrompt.ts", import.meta.url), "utf8");
const compiled = transformSync(source, { loader: "ts", format: "cjs" }).code;

function loadModule(storageMap) {
  const mod = { exports: {} };
  const localStorage = storageMap
    ? {
        getItem(k) {
          return storageMap.has(k) ? storageMap.get(k) : null;
        },
        setItem(k, v) {
          storageMap.set(k, String(v));
        },
      }
    : undefined;
  const fn = new Function("exports", "module", "localStorage", compiled);
  fn(mod.exports, mod, localStorage);
  return mod.exports;
}

test("formatTerminalPromptWithPaths formats text and deduplicates paths", () => {
  const {
    formatTerminalPromptWithPaths,
    isAgyNativeImagePath,
    partitionAgyAttachmentPaths,
    formatAgyPromptAfterImagePaste,
    DEFAULT_AGY_IMAGE_ONLY_PROMPT,
  } = loadModule(new Map());
  assert.equal(formatTerminalPromptWithPaths("  hello\r\nworld  ", []), "hello\nworld");
  assert.equal(
    formatTerminalPromptWithPaths("", ["C:/a/b.png"]),
    "请查看以下附件文件：\n- C:/a/b.png",
  );
  assert.equal(
    formatTerminalPromptWithPaths("请分析截图", [
      "C:/My Files/shot 1.png",
      "C:/My Files/shot 1.png",
      "D:\\code\\note.txt",
    ]),
    '请分析截图\n\n附件文件：\n- "C:/My Files/shot 1.png"\n- D:\\code\\note.txt',
  );

  assert.equal(isAgyNativeImagePath("C:\\Users\\油彬\\shot.PNG"), true);
  assert.equal(isAgyNativeImagePath("/tmp/icon.svg"), true);
  assert.equal(isAgyNativeImagePath("/tmp/doc.pdf"), false);
  assert.equal(isAgyNativeImagePath("/tmp/bad\n.png"), false);
  assert.equal(isAgyNativeImagePath("/tmp/bad\x1b.png"), false);

  assert.deepEqual(
    partitionAgyAttachmentPaths([
      "C:/a/1.png",
      "C:/a/spec.pdf",
      "C:/a/1.png",
      "C:/a/2.webp",
      "C:/a/log.txt",
    ]),
    {
      nativeImagePaths: ["C:/a/1.png", "C:/a/2.webp"],
      fallbackPaths: ["C:/a/spec.pdf", "C:/a/log.txt"],
    },
  );

  assert.equal(formatAgyPromptAfterImagePaste("看下报错", 2, [], true), "看下报错");
  assert.equal(formatAgyPromptAfterImagePaste("  ", 1, [], true), DEFAULT_AGY_IMAGE_ONLY_PROMPT);
  assert.equal(formatAgyPromptAfterImagePaste("", 1, [], false), "");
  assert.equal(
    formatAgyPromptAfterImagePaste("看下报错", 1, ["C:/a/spec.pdf"], true),
    "看下报错\n\n附件文件：\n- C:/a/spec.pdf",
  );
  assert.equal(
    formatAgyPromptAfterImagePaste("", 0, ["C:/a/1.png"], true),
    "请查看以下附件文件：\n- C:/a/1.png",
  );
});

test("clampAgySplitRatio bounds values and falls back on non-finite", () => {
  const { clampAgySplitRatio, DEFAULT_AGY_SPLIT_RATIO } = loadModule(new Map());
  assert.equal(clampAgySplitRatio(Number.NaN), DEFAULT_AGY_SPLIT_RATIO);
  assert.equal(clampAgySplitRatio(Number.POSITIVE_INFINITY), DEFAULT_AGY_SPLIT_RATIO);
  assert.equal(clampAgySplitRatio(0.1), 0.25);
  assert.equal(clampAgySplitRatio(0.95), 0.72);
  assert.equal(clampAgySplitRatio(0.55), 0.55);
});

test("the worldline defaults to two thirds of the workspace and persists changes", () => {
  const { loadAgySplitRatio, saveAgySplitRatio } = loadModule(new Map());
  assert.equal(loadAgySplitRatio(), 2 / 3);
  saveAgySplitRatio(0.62);
  assert.equal(loadAgySplitRatio(), 0.62);
});

test("reconcileOptimisticTurns and mergeAgyTurnsWithOptimistic keep optimistic user turns immediate and deduplicated", () => {
  const { reconcileOptimisticTurns, mergeAgyTurnsWithOptimistic } = loadModule(new Map());
  const turn1 = { index: 1, prompt: "first", promptTimestamp: 100, response: "ok" };
  const turn2 = { index: 2, prompt: "second", promptTimestamp: 200, response: null };

  const opt1 = { id: 1, prompt: "second", images: ["C:/tmp/shot.png"], timestamp: 199, baseTurnCount: 1 };
  const opt2 = { id: 2, prompt: "third", timestamp: 299, baseTurnCount: 2 };

  // Real turns only has turn1 -> both optimistic turns remain visible in sequence.
  const mergedBefore = mergeAgyTurnsWithOptimistic([turn1], [opt1, opt2]);
  assert.equal(mergedBefore.length, 3);
  assert.equal(mergedBefore[1].index, 2);
  assert.equal(mergedBefore[1].prompt, "second");
  assert.deepEqual(mergedBefore[1].images, ["C:/tmp/shot.png"]);
  assert.equal(mergedBefore[2].index, 3);
  assert.equal(mergedBefore[2].prompt, "third");
  assert.deepEqual(mergedBefore[2].images, []);

  // Once real turns includes turn2, opt1 is reconciled out while opt2 stays.
  assert.deepEqual(reconcileOptimisticTurns([turn1, turn2], [opt1, opt2]), [opt2]);
  const mergedMid = mergeAgyTurnsWithOptimistic([turn1, turn2], [opt1, opt2]);
  assert.equal(mergedMid.length, 3);
  assert.equal(mergedMid[1].prompt, "second");
  assert.equal(mergedMid[2].index, 3);
  assert.equal(mergedMid[2].prompt, "third");

  // Once turn3 arrives, optimistic list drains cleanly.
  const turn3 = { index: 3, prompt: "third", promptTimestamp: 300, response: "done" };
  assert.deepEqual(reconcileOptimisticTurns([turn1, turn2, turn3], [opt1, opt2]), []);
  assert.equal(mergeAgyTurnsWithOptimistic([turn1, turn2, turn3], [opt1, opt2]).length, 3);
});

test("encodeSoftMultilineTerminalChunks uses atomic ESC+CR soft newlines and preserves UTF-8 boundaries", () => {
  const { encodeSoftMultilineTerminalChunks } = loadModule(new Map());
  assert.deepEqual(encodeSoftMultilineTerminalChunks(""), []);

  const payload = "what's this\r\n\r\n附件文件：\n- C:\\Users\\油彬\\image.png";
  const chunks = encodeSoftMultilineTerminalChunks(payload, 6);
  assert.ok(chunks.length > 1);

  const decoder = new TextDecoder("utf-8", { fatal: true });
  const merged = [];
  let softNewlineChunks = 0;
  for (const chunk of chunks) {
    assert.ok(chunk.length <= 6);
    if (chunk.length === 2 && chunk[0] === 0x1b && chunk[1] === 0x0d) {
      softNewlineChunks += 1;
    } else {
      assert.notEqual(chunk[chunk.length - 1], 0x1b);
    }
    decoder.decode(chunk);
    for (const b of chunk) merged.push(b);
  }
  assert.equal(softNewlineChunks, 3);

  for (let i = 0; i < merged.length; i++) {
    assert.notEqual(merged[i], 0x0a, "no raw LF should be emitted");
    if (merged[i] === 0x0d) {
      assert.ok(i > 0 && merged[i - 1] === 0x1b, "every CR must be preceded by ESC");
    }
  }

  const decoded = new TextDecoder().decode(Uint8Array.from(merged));
  assert.equal(
    decoded,
    "what's this\x1b\r\x1b\r附件文件：\x1b\r- C:\\Users\\油彬\\image.png",
  );
});

test("sanitizeTerminalPromptText strips stray ESC and C0 control bytes without losing text", () => {
  const { sanitizeTerminalPromptText, encodeSoftMultilineTerminalChunks } = loadModule(new Map());
  assert.equal(
    sanitizeTerminalPromptText("hello\x1b[31m\x00\x03\x08\x15\x7f\tworld\r\n下一行"),
    "hello[31m\tworld\n下一行",
  );
  const chunks = encodeSoftMultilineTerminalChunks("测试\x1b内容\n第二行", 16);
  const decoded = new TextDecoder().decode(Uint8Array.from(chunks.flatMap((c) => Array.from(c))));
  assert.equal(decoded, "测试内容\x1b\r第二行");
});

function summarizeSteps(steps) {
  return steps.map((step) => {
    if (step.kind === "text") {
      return { kind: "text", text: step.text, delayAfterMs: step.delayAfterMs };
    }
    return {
      kind: "bytes",
      bytes: Array.from(step.bytes),
      delayAfterMs: step.delayAfterMs,
    };
  });
}

test("buildAgyAskKeySteps encodes single-select, multi-select, write-in, >9 options, and skip", () => {
  const { buildAgyAskKeySteps, buildAgyAskSkipSteps } = loadModule(new Map());

  // Single-select 1..9 uses direct Choice key without extra Enter.
  const singleFast = buildAgyAskKeySteps(
    [{ options: ["Alpha", "Beta"], isMultiSelect: false }],
    [{ selectedIndices: [1], customText: "" }],
  );
  assert.deepEqual(summarizeSteps(singleFast), [
    { kind: "bytes", bytes: [0x32], delayAfterMs: 85 },
  ]);

  // Single-select >=10 uses Down arrows + Enter.
  const tenOptions = Array.from({ length: 11 }, (_, i) => `Opt ${i + 1}`);
  const singleOverflow = buildAgyAskKeySteps(
    [{ options: tenOptions, isMultiSelect: false }],
    [{ selectedIndices: [9], customText: "" }],
  );
  assert.deepEqual(summarizeSteps(singleOverflow), [
    ...Array.from({ length: 9 }, () => ({ kind: "bytes", bytes: [0x1b, 0x5b, 0x42], delayAfterMs: 25 })),
    { kind: "bytes", bytes: [0x0d], delayAfterMs: 85 },
  ]);

  // Single-select write-in (<9 options): digit(optionCount+1), text, Enter.
  const singleCustomSmall = buildAgyAskKeySteps(
    [{ options: ["A", "B"], isMultiSelect: false }],
    [{ selectedIndices: [], customText: "custom\nline" }],
  );
  assert.deepEqual(summarizeSteps(singleCustomSmall), [
    { kind: "bytes", bytes: [0x33], delayAfterMs: 150 },
    { kind: "text", text: "custom\nline", delayAfterMs: 100 },
    { kind: "bytes", bytes: [0x0d], delayAfterMs: 150 },
  ]);

  // Single-select write-in (>=9 options): optionCount Downs + Enter, text, Enter.
  const nineOptions = Array.from({ length: 9 }, (_, i) => `Opt ${i + 1}`);
  const singleCustomLarge = buildAgyAskKeySteps(
    [{ options: nineOptions, isMultiSelect: false }],
    [{ selectedIndices: [], customText: "other" }],
  );
  assert.deepEqual(summarizeSteps(singleCustomLarge), [
    ...Array.from({ length: 9 }, () => ({ kind: "bytes", bytes: [0x1b, 0x5b, 0x42], delayAfterMs: 25 })),
    { kind: "bytes", bytes: [0x0d], delayAfterMs: 150 },
    { kind: "text", text: "other", delayAfterMs: 100 },
    { kind: "bytes", bytes: [0x0d], delayAfterMs: 150 },
  ]);

  // Multi-select (<9): toggles selected indices in order then Enter.
  const multiChoices = buildAgyAskKeySteps(
    [{ options: ["X", "Y", "Z"], isMultiSelect: true }],
    [{ selectedIndices: [2, 0], customText: "" }],
  );
  assert.deepEqual(summarizeSteps(multiChoices), [
    { kind: "bytes", bytes: [0x31], delayAfterMs: 45 },
    { kind: "bytes", bytes: [0x33], delayAfterMs: 45 },
    { kind: "bytes", bytes: [0x0d], delayAfterMs: 90 },
  ]);

  // Multi-select with >=10 options + write-in: uses Space for >=9 and Down+Enter to reach write-in.
  const multiOverflowCustom = buildAgyAskKeySteps(
    [{ options: tenOptions, isMultiSelect: true }],
    [{ selectedIndices: [1, 9], customText: "extra" }],
  );
  assert.deepEqual(summarizeSteps(multiOverflowCustom), [
    { kind: "bytes", bytes: [0x32], delayAfterMs: 45 },
    ...Array.from({ length: 8 }, () => ({ kind: "bytes", bytes: [0x1b, 0x5b, 0x42], delayAfterMs: 25 })),
    { kind: "bytes", bytes: [0x20], delayAfterMs: 45 },
    // Move from cursor=9 to write-in at index 11 (2 Downs), Enter, text, Enter
    { kind: "bytes", bytes: [0x1b, 0x5b, 0x42], delayAfterMs: 25 },
    { kind: "bytes", bytes: [0x1b, 0x5b, 0x42], delayAfterMs: 25 },
    { kind: "bytes", bytes: [0x0d], delayAfterMs: 150 },
    { kind: "text", text: "extra", delayAfterMs: 100 },
    { kind: "bytes", bytes: [0x0d], delayAfterMs: 150 },
  ]);

  // Mixed multi-question (single + skipped + multi with custom).
  const mixed = buildAgyAskKeySteps(
    [
      { options: ["Yes", "No"], isMultiSelect: false },
      { options: ["P1", "P2"], isMultiSelect: false },
      { options: ["F1", "F2"], isMultiSelect: true },
    ],
    [
      { selectedIndices: [0], customText: "" },
      { selectedIndices: [], customText: "", skipped: true },
      { selectedIndices: [1], customText: "more" },
    ],
  );
  assert.deepEqual(summarizeSteps(mixed), [
    { kind: "bytes", bytes: [0x31], delayAfterMs: 85 },
    { kind: "bytes", bytes: [0x1b], delayAfterMs: 90 },
    { kind: "bytes", bytes: [0x32], delayAfterMs: 45 },
    { kind: "bytes", bytes: [0x33], delayAfterMs: 150 },
    { kind: "text", text: "more", delayAfterMs: 100 },
    { kind: "bytes", bytes: [0x0d], delayAfterMs: 150 },
  ]);

  // First question manual custom input followed by subsequent option selections / skips.
  const firstCustomThenOptions = buildAgyAskKeySteps(
    [
      { options: ["CLI 参数", "配置文件"], isMultiSelect: false },
      { options: ["仅创建在 ~/.nova/skills/sql-picker", "同步到仓库"], isMultiSelect: false },
      { options: ["(Recommended) 查 CLS refer 字段", "精确匹配"], isMultiSelect: false },
    ],
    [
      { selectedIndices: [], customText: "  看看skill的规范是用什么  " },
      { selectedIndices: [0], customText: "" },
      { selectedIndices: [0], customText: "" },
    ],
  );
  assert.deepEqual(summarizeSteps(firstCustomThenOptions), [
    { kind: "bytes", bytes: [0x33], delayAfterMs: 150 },
    { kind: "text", text: "看看skill的规范是用什么", delayAfterMs: 100 },
    { kind: "bytes", bytes: [0x0d], delayAfterMs: 150 },
    { kind: "bytes", bytes: [0x31], delayAfterMs: 85 },
    { kind: "bytes", bytes: [0x31], delayAfterMs: 85 },
  ]);

  const firstCustomOnlyRestSkipped = buildAgyAskKeySteps(
    [
      { options: ["Opt1", "Opt2"], isMultiSelect: false },
      { options: ["Q2A", "Q2B"], isMultiSelect: false },
      { options: ["Q3A", "Q3B"], isMultiSelect: false },
    ],
    [
      { selectedIndices: [], customText: "自定义第一题" },
      { selectedIndices: [], customText: "", skipped: true },
      { selectedIndices: [1], customText: "" },
    ],
  );
  assert.deepEqual(summarizeSteps(firstCustomOnlyRestSkipped), [
    { kind: "bytes", bytes: [0x33], delayAfterMs: 150 },
    { kind: "text", text: "自定义第一题", delayAfterMs: 100 },
    { kind: "bytes", bytes: [0x0d], delayAfterMs: 150 },
    { kind: "bytes", bytes: [0x1b], delayAfterMs: 90 },
    { kind: "bytes", bytes: [0x32], delayAfterMs: 85 },
  ]);

  // Skip steps use ESC with >= 80ms delay between steps.
  const skips = buildAgyAskSkipSteps(2);
  assert.deepEqual(summarizeSteps(skips), [
    { kind: "bytes", bytes: [0x1b], delayAfterMs: 90 },
    { kind: "bytes", bytes: [0x1b], delayAfterMs: 90 },
  ]);
  for (const s of skips) {
    assert.ok((s.delayAfterMs ?? 0) >= 80);
  }
});

test("findActivePendingAgyAsk only returns pending ask on the last unresolved turn", () => {
  const { findActivePendingAgyAsk } = loadModule(new Map());
  assert.equal(findActivePendingAgyAsk([]), null);

  const pendingAsk = {
    id: "2",
    stepIndex: 2,
    questions: [{ question: "Q", options: ["A"], isMultiSelect: false }],
    status: "pending",
  };
  const answeredAsk = { ...pendingAsk, id: "1", stepIndex: 1, status: "answered" };

  // Old turn pending ask is ignored when a newer turn exists.
  assert.equal(
    findActivePendingAgyAsk([
      { index: 1, prompt: "u1", promptTimestamp: 1, asks: [pendingAsk], response: null },
      { index: 2, prompt: "u2", promptTimestamp: 2, asks: [], response: null },
    ]),
    null,
  );

  // Last turn with a final response returns null even if asks array had stale pending.
  assert.equal(
    findActivePendingAgyAsk([
      { index: 1, prompt: "u1", promptTimestamp: 1, asks: [pendingAsk], response: "done" },
    ]),
    null,
  );

  // Last turn without response returns the latest pending ask.
  assert.deepEqual(
    findActivePendingAgyAsk([
      { index: 1, prompt: "u1", promptTimestamp: 1, asks: [answeredAsk, pendingAsk], response: null },
    ]),
    pendingAsk,
  );

  // Earlier assistant response (stepIndex < ask.stepIndex) keeps pending ask interactive,
  // while a later assistant response (stepIndex > ask.stepIndex) supersedes it.
  assert.deepEqual(
    findActivePendingAgyAsk([
      {
        index: 1,
        prompt: "u1",
        promptTimestamp: 1,
        asks: [pendingAsk],
        response: "阶段说明",
        responses: [{ stepIndex: 1, text: "阶段说明" }],
      },
    ]),
    pendingAsk,
  );
  assert.equal(
    findActivePendingAgyAsk([
      {
        index: 1,
        prompt: "u1",
        promptTimestamp: 1,
        asks: [pendingAsk],
        response: "最终结论",
        responses: [
          { stepIndex: 1, text: "阶段说明" },
          { stepIndex: 3, text: "最终结论" },
        ],
      },
    ]),
    null,
  );
});

test("computeTerminalWriteGuardDelayMs respects ESC, resize, and control-reply cooldowns", () => {
  const {
    computeTerminalWriteGuardDelayMs,
    TERMINAL_ESC_GUARD_MS,
    TERMINAL_RESIZE_GUARD_MS,
    TERMINAL_CONTROL_REPLY_GUARD_MS,
  } = loadModule(new Map());

  assert.equal(computeTerminalWriteGuardDelayMs({ now: 1000 }), 0);
  assert.equal(
    computeTerminalWriteGuardDelayMs({ now: 1000, lastCancelAt: 960 }),
    TERMINAL_ESC_GUARD_MS - 40,
  );
  assert.equal(
    computeTerminalWriteGuardDelayMs({ now: 1000, lastResizeAt: 970 }),
    TERMINAL_RESIZE_GUARD_MS - 30,
  );
  assert.equal(
    computeTerminalWriteGuardDelayMs({ now: 1000, lastControlReplyAt: 985 }),
    TERMINAL_CONTROL_REPLY_GUARD_MS - 15,
  );
  assert.equal(
    computeTerminalWriteGuardDelayMs({
      now: 1000,
      lastCancelAt: 990,
      lastResizeAt: 995,
      lastControlReplyAt: 998,
    }),
    TERMINAL_ESC_GUARD_MS - 10,
  );
  assert.equal(
    computeTerminalWriteGuardDelayMs({
      now: 2000,
      lastCancelAt: 1000,
      lastResizeAt: 1000,
      lastControlReplyAt: 1000,
    }),
    0,
  );
});

test("classifyTerminalOutboundBytes distinguishes bare Esc, control replies, control keys, and user text", () => {
  const { classifyTerminalOutboundBytes } = loadModule(new Map());
  const enc = (s) => new TextEncoder().encode(s);

  assert.equal(classifyTerminalOutboundBytes(new Uint8Array([])), "controlKey");
  assert.equal(classifyTerminalOutboundBytes(new Uint8Array([0x1b])), "bareEsc");
  assert.equal(classifyTerminalOutboundBytes(enc("\x1b[I")), "controlReply");
  assert.equal(classifyTerminalOutboundBytes(enc("\x1b[O")), "controlReply");
  assert.equal(classifyTerminalOutboundBytes(enc("\x1b[12;1R")), "controlReply");
  assert.equal(classifyTerminalOutboundBytes(enc("\x1b]11;rgb:ffff/ffff/ffff\x1b\\")), "controlReply");
  assert.equal(classifyTerminalOutboundBytes(enc("\x1b[A")), "controlKey");
  assert.equal(classifyTerminalOutboundBytes(new Uint8Array([0x0d])), "controlKey");
  assert.equal(classifyTerminalOutboundBytes(new Uint8Array([0x03])), "controlKey");
  assert.equal(classifyTerminalOutboundBytes(new Uint8Array([0x1b, 0x0d])), "controlKey");
  assert.equal(classifyTerminalOutboundBytes(new Uint8Array([0x1b, 0x6d])), "controlKey");
  assert.equal(classifyTerminalOutboundBytes(enc("a")), "userText");
  assert.equal(classifyTerminalOutboundBytes(enc("你好")), "userText");
});

test("detectDroppedFirstChar detects missing leading Unicode code point only", () => {
  const { detectDroppedFirstChar } = loadModule(new Map());

  assert.equal(detectDroppedFirstChar("帮我排查问题", "帮我排查问题"), false);
  assert.equal(detectDroppedFirstChar("帮我排查问题", "我排查问题"), true);
  assert.equal(detectDroppedFirstChar("hello world", "ello world"), true);
  assert.equal(detectDroppedFirstChar("🚀launch", "launch"), true);
  assert.equal(detectDroppedFirstChar("a", "a"), false);
  assert.equal(detectDroppedFirstChar("单", ""), false);
  assert.equal(detectDroppedFirstChar("hello", "world"), false);
});

test("deriveAgyBackgroundTasks preserves cross-turn running tasks and reconciles live task count", () => {
  const { deriveAgyBackgroundTasks } = loadModule(new Map());
  const turns = [
    {
      index: 1,
      prompt: "排查问题",
      promptTimestamp: 1000,
      backgroundTasks: [
        {
          id: "conv/task-5",
          shortId: "5",
          command: "git status; rg -n confirm",
          running: true,
          startedAt: 1500,
          status: "running",
        },
        {
          id: "conv/task-6",
          shortId: "6",
          command: "old finished task",
          running: false,
          startedAt: 1600,
          status: "completed",
        },
      ],
    },
    {
      index: 2,
      prompt: "优化",
      promptTimestamp: 2000,
      backgroundTasks: [
        {
          id: "conv/task-12",
          shortId: "12",
          command: "npm run check",
          running: false,
          startedAt: 2500,
          status: "completed",
        },
      ],
    },
  ];

  // Turn 1 running task persists across turns, latest-turn finished task is included for toggle, old turn finished task is omitted.
  const active = deriveAgyBackgroundTasks(turns, { running: false, terminalReady: true, liveTaskCount: 1 });
  assert.deepEqual(
    active.map((t) => [t.id, t.running, t.status]),
    [
      ["conv/task-5", true, "running"],
      ["conv/task-12", false, "completed"],
    ],
  );

  // Live taskCount=0 reconciles running tasks to finished, and when idle hides the panel.
  assert.deepEqual(
    deriveAgyBackgroundTasks(turns, { running: false, terminalReady: true, liveTaskCount: 0 }),
    [],
  );

  // While turn is running and liveTaskCount=0, latest-turn finished task remains visible under toggle.
  const whileRunning = deriveAgyBackgroundTasks(turns, { running: true, terminalReady: true, liveTaskCount: 0 });
  assert.deepEqual(
    whileRunning.map((t) => [t.id, t.running]),
    [["conv/task-12", false]],
  );

  // When terminal reports liveTaskCount > transcript running count (e.g. Ctrl+B before flush), synthesize fallback row.
  const fallback = deriveAgyBackgroundTasks([], { running: true, terminalReady: true, liveTaskCount: 1 });
  assert.equal(fallback.length, 1);
  assert.equal(fallback[0].running, true);
  assert.equal(fallback[0].shortId, "后台");
});

test("CLI turn search item IDs encode and decode user prompts and segmented responses without collisions", () => {
  const {
    CLI_TURN_ITEM_STRIDE,
    cliTurnUserItemId,
    cliTurnResponseItemId,
    parseCliTurnItemId,
  } = loadModule(new Map());

  assert.equal(CLI_TURN_ITEM_STRIDE, 100_000);
  const u1 = cliTurnUserItemId(1);
  const r10 = cliTurnResponseItemId(1, 0);
  const r11 = cliTurnResponseItemId(1, 1);
  const u2 = cliTurnUserItemId(2);
  assert.equal(u1, 100_000);
  assert.equal(r10, 100_001);
  assert.equal(r11, 100_002);
  assert.equal(u2, 200_000);

  assert.deepEqual(parseCliTurnItemId(u1), { turnIndex: 1, kind: "user" });
  assert.deepEqual(parseCliTurnItemId(r10), { turnIndex: 1, kind: "response", responseIndex: 0 });
  assert.deepEqual(parseCliTurnItemId(r11), { turnIndex: 1, kind: "response", responseIndex: 1 });
  assert.deepEqual(parseCliTurnItemId(u2), { turnIndex: 2, kind: "user" });
  assert.equal(parseCliTurnItemId(0), null);
  assert.equal(parseCliTurnItemId(42), null);
  assert.equal(parseCliTurnItemId(-1), null);
});

test("consumeAltScreenWheelDelta accumulates trackpad deltas, resets on reversal/idle, and caps bursts", () => {
  const {
    ALT_SCREEN_SCROLL_UP_BYTES,
    ALT_SCREEN_SCROLL_DOWN_BYTES,
    classifyTerminalOutboundBytes,
    consumeAltScreenWheelDelta,
  } = loadModule(new Map());

  assert.deepEqual([...ALT_SCREEN_SCROLL_UP_BYTES], [0x1b, 0x5b, 0x31, 0x3b, 0x32, 0x41]);
  assert.deepEqual([...ALT_SCREEN_SCROLL_DOWN_BYTES], [0x1b, 0x5b, 0x31, 0x3b, 0x32, 0x42]);
  assert.equal(classifyTerminalOutboundBytes(ALT_SCREEN_SCROLL_UP_BYTES), "controlKey");
  assert.equal(classifyTerminalOutboundBytes(ALT_SCREEN_SCROLL_DOWN_BYTES), "controlKey");

  const state = { accumPx: 0, lastAt: 0 };
  // Sub-threshold trackpad events accumulate across ticks.
  assert.equal(consumeAltScreenWheelDelta(state, { deltaY: -45, now: 1000 }), 0);
  assert.equal(consumeAltScreenWheelDelta(state, { deltaY: -45, now: 1050 }), -1);
  assert.equal(state.accumPx, -10);

  // Direction reversal discards prior remainder.
  assert.equal(consumeAltScreenWheelDelta(state, { deltaY: 90, now: 1100 }), 1);
  assert.equal(state.accumPx, 10);

  // Idle gap resets stale remainder.
  assert.equal(consumeAltScreenWheelDelta(state, { deltaY: 75, now: 2000 }), 0);
  assert.equal(state.accumPx, 75);

  // Line mode and burst clamping.
  assert.equal(consumeAltScreenWheelDelta(state, { deltaY: 3, deltaMode: 1, now: 2050 }), 2);
  assert.equal(consumeAltScreenWheelDelta(state, { deltaY: -9999, now: 2100 }), -3);
  assert.equal(state.accumPx, 0);
});

test("isAgySlashUiCommand distinguishes pure CLI commands from task-bearing /swarm prompts", () => {
  const {
    isAgySlashUiCommand,
    AGY_SWARM_BOARD_SHORTCUT_BYTES,
    classifyTerminalOutboundBytes,
  } = loadModule(new Map());

  assert.equal(isAgySlashUiCommand("排查性能"), false);
  assert.equal(isAgySlashUiCommand("/swarm 看下目前交互和响应速度优化点"), false);
  assert.equal(isAgySlashUiCommand("/plan 重构终端状态管理"), false);
  assert.equal(isAgySlashUiCommand("/swarm"), true);
  assert.equal(isAgySlashUiCommand("/swarm board"), true);
  assert.equal(isAgySlashUiCommand("/swarm status"), true);
  assert.equal(isAgySlashUiCommand("/model"), true);
  assert.equal(isAgySlashUiCommand("/model gemini-4-neon-xhigh"), true);
  assert.equal(isAgySlashUiCommand("/agents"), true);
  assert.equal(isAgySlashUiCommand("/agents list"), true);
  assert.equal(isAgySlashUiCommand("/artifact"), true);
  assert.equal(isAgySlashUiCommand("/artifact open"), true);
  assert.equal(isAgySlashUiCommand("/diff --stat"), true);
  assert.equal(isAgySlashUiCommand("/config mode"), true);
  assert.equal(isAgySlashUiCommand("/changelog recent"), true);
  assert.equal(isAgySlashUiCommand("/tasks"), true);

  assert.deepEqual([...AGY_SWARM_BOARD_SHORTCUT_BYTES], [0x1b, 0x73]);
  assert.equal(classifyTerminalOutboundBytes(AGY_SWARM_BOARD_SHORTCUT_BYTES), "controlKey");
});

test("deriveAgySwarmDisplay separates workers from coordinator/aux and reconciles live subagent count", () => {
  const { deriveAgySwarmDisplay } = loadModule(new Map());
  assert.equal(deriveAgySwarmDisplay(null, { terminalReady: true, liveSubagentCount: 0 }), null);

  const swarm = {
    title: "Vega 性能优化排查",
    goalTitle: "Audit Vega speed",
    goalLine: "Pinpoint rendering and API bottlenecks.",
    postCount: 5,
    activeWorkers: 2,
    totalWorkers: 3,
    members: [
      { name: "ui-render", role: "worker", state: "working", isAux: false, task: "Audit Vue rendering" },
      { name: "api-realtime", role: "worker", state: "working", isAux: false, task: "Audit SSE and API" },
      { name: "ux-flow", role: "worker", state: "waiting", isAux: false, task: "Audit UX friction", lastPostSeq: 5 },
      { name: "monitor", role: "worker", state: "waiting", isAux: true },
      { name: "coordinator", role: "coordinator", state: "waiting", isAux: false },
    ],
    latestPost: { seq: 5, agent: "ux-flow", time: "2026-12-04 18:02:54", summary: "@coordinator [done] 审计完成" },
  };

  const live = deriveAgySwarmDisplay(swarm, { terminalReady: true, liveSubagentCount: 2 });
  assert.equal(live.title, "Vega 性能优化排查");
  assert.equal(live.activeWorkers, 2);
  assert.equal(live.waitingWorkers, 1);
  assert.equal(live.totalWorkers, 3);
  assert.deepEqual(
    live.workers.map((w) => [w.name, w.state]),
    [
      ["ui-render", "working"],
      ["api-realtime", "working"],
      ["ux-flow", "waiting"],
    ],
  );
  assert.deepEqual(live.auxMembers.map((m) => m.name), ["monitor"]);

  // Live subagent count = 0 settles stale working workers to waiting.
  const settled = deriveAgySwarmDisplay(swarm, { terminalReady: true, liveSubagentCount: 0 });
  assert.equal(settled.activeWorkers, 0);
  assert.equal(settled.waitingWorkers, 3);
  assert.deepEqual(
    settled.workers.map((w) => w.state),
    ["waiting", "waiting", "waiting"],
  );

  // Offline terminal settles both working and waiting workers to stopped.
  const offline = deriveAgySwarmDisplay(swarm, { terminalReady: false, liveSubagentCount: null });
  assert.equal(offline.activeWorkers, 0);
  assert.equal(offline.waitingWorkers, 0);
  assert.deepEqual(
    offline.workers.map((w) => w.state),
    ["stopped", "stopped", "stopped"],
  );

  // All-killed finished swarm reports totalWorkers = 0, waitingWorkers = 0, while retaining workers list.
  const allKilled = deriveAgySwarmDisplay(
    {
      ...swarm,
      activeWorkers: 0,
      totalWorkers: 0,
      members: [
        { name: "ui-render", role: "worker", state: "killed", isAux: false },
        { name: "ux-flow", role: "worker", state: "killed", isAux: false },
        { name: "monitor", role: "worker", state: "waiting", isAux: true },
        { name: "coordinator", role: "coordinator", state: "waiting", isAux: false },
      ],
    },
    { terminalReady: true, liveSubagentCount: 0 },
  );
  assert.equal(allKilled.activeWorkers, 0);
  assert.equal(allKilled.waitingWorkers, 0);
  assert.equal(allKilled.totalWorkers, 0);
  assert.equal(allKilled.workers.length, 2);
});

test("findActivePendingAgyAsk skips trailing empty turns while respecting newer user turns", () => {
  const { findActivePendingAgyAsk } = loadModule(new Map());
  const pendingAsk = {
    id: "12",
    stepIndex: 12,
    questions: [{ question: "Choose?", options: ["A", "B"], isMultiSelect: false, answers: [], skipped: false }],
    status: "pending",
  };

  // Trailing empty turn (blank prompt and no payload) does not hide an active pending ask on the prior turn.
  const withTrailingEmpty = [
    { index: 1, prompt: "decide", promptTimestamp: 100, response: null, responses: [], asks: [pendingAsk], backgroundTasks: [] },
    { index: 2, prompt: "   ", promptTimestamp: 200, response: null, responses: [], asks: [], backgroundTasks: [] },
  ];
  assert.equal(findActivePendingAgyAsk(withTrailingEmpty)?.id, "12");

  // A real newer user turn supersedes an older unresolved ask.
  const withNewerUserTurn = [
    { index: 1, prompt: "decide", promptTimestamp: 100, response: null, responses: [], asks: [pendingAsk], backgroundTasks: [] },
    { index: 2, prompt: "next request", promptTimestamp: 200, response: null, responses: [], asks: [], backgroundTasks: [] },
  ];
  assert.equal(findActivePendingAgyAsk(withNewerUserTurn), null);

  // A response with stepIndex > ask.stepIndex on the same turn closes the ask.
  const answeredSameTurn = [
    { index: 1, prompt: "decide", promptTimestamp: 100, response: "ok", responses: [{ stepIndex: 15, text: "ok" }], asks: [pendingAsk], backgroundTasks: [] },
  ];
  assert.equal(findActivePendingAgyAsk(answeredSameTurn), null);
});

test("buildDevinCancelSteps emits double Esc with safe spacing and Devin slash commands are classified accurately", () => {
  const { buildDevinCancelSteps, isAgySlashUiCommand } = loadModule(new Map());

  const cancelSteps = buildDevinCancelSteps();
  assert.deepEqual(summarizeSteps(cancelSteps), [
    { kind: "bytes", bytes: [0x1b], delayAfterMs: 95 },
    { kind: "bytes", bytes: [0x1b], delayAfterMs: undefined },
  ]);

  // Devin control slash commands with or without arguments stay UI commands (do not create optimistic turns).
  for (const cmd of [
    "/shortcuts",
    "/billing",
    "/context",
    "/session-stats",
    "/workspace",
    "/add-dir ../shared",
    "/undo-add-dir",
    "/remove-dir ../shared",
    "/rename Inspect Latest Commit",
    "/share",
    "/bug report",
    "/new",
    "/cloud",
  ]) {
    assert.equal(isAgySlashUiCommand(cmd), true, `expected UI command: ${cmd}`);
  }

  // Prompt-bearing Devin slash commands with arguments remain normal turns.
  for (const prompt of [
    "/ask 最近一次提交改了什么",
    "/plan 重构 Devin watcher",
    "/btw 顺便看下测试覆盖",
    "/goal 完成全部迁移",
    "/handoff 总结当前进度",
  ]) {
    assert.equal(isAgySlashUiCommand(prompt), false, `expected prompt turn: ${prompt}`);
  }
});

test("deriveAgyBackgroundTasks trims stale timers and oldest tasks when liveTaskCount is lower than transcript running count", () => {
  const { deriveAgyBackgroundTasks } = loadModule(new Map());
  const turns = [
    {
      index: 1,
      prompt: "启动预览",
      promptTimestamp: 1000,
      backgroundTasks: [
        { id: "c/task-52", shortId: "52", command: "Timer: 20s, Prompt: check build", running: true, startedAt: 1000, status: "running" },
        { id: "c/task-146", shortId: "146", command: "npx.cmd vite --config old", running: true, startedAt: 2000, status: "running" },
      ],
    },
    {
      index: 2,
      prompt: "重启预览",
      promptTimestamp: 3000,
      backgroundTasks: [
        { id: "c/task-161", shortId: "161", command: "npx.cmd vite --config web", running: true, startedAt: 5000, status: "running" },
      ],
    },
  ];

  const trimmed = deriveAgyBackgroundTasks(turns, {
    running: false,
    terminalReady: true,
    liveTaskCount: 1,
  });
  assert.deepEqual(
    trimmed.map((t) => [t.id, t.running, t.status]),
    [["c/task-161", true, "running"]],
  );
});

test("isTerminalAutoReplyBytes matches terminal auto replies but not user keys", () => {
  const { isTerminalAutoReplyBytes } = loadModule(new Map());
  const bytes = (s) => new Uint8Array(Array.from(Buffer.from(s, "latin1")));
  // 自动应答/焦点回报：次视图与回放期间必须被吞掉，否则会打断目标机 CLI。
  for (const seq of [
    "\x1b[I", // focus in
    "\x1b[O", // focus out
    "\x1b[12;40R", // CPR
    "\x1b[0n", // DSR
    "\x1b[?1;2c", // DA1
    "\x1b[>0;276;0c", // DA2
    "\x1b[?1;2$y", // DECRPM
    "\x1b[?0u", // Kitty 键盘查询应答
    "\x1b[?1u", // Kitty 键盘查询应答 (flags=1)
    "\x1b[8;24;80t", // window report
    "\x1b]11;rgb:1418/1418/2121\x1b\\", // OSC colour reply
    "\x1bP1$r0m\x1b\\", // DCS reply
  ]) {
    assert.equal(isTerminalAutoReplyBytes(bytes(seq)), true, `expected auto reply: ${JSON.stringify(seq)}`);
  }
  // 用户真实按键绝不能被误判成自动应答。
  for (const seq of [
    "\x1b", // bare Esc（取消）
    "\x1b\r", // Shift+Enter 软换行
    "\x1bm", // Alt+M
    "\x1bs", // Alt+S
    "\x1b[A",
    "\x1b[B",
    "\x1b[C",
    "\x1b[D",
    "\x1b[H",
    "\x1b[F",
    "\x1b[15~",
    "\x1b[200~",
    "\x1b[13;2u", // Kitty Shift+Enter
    "\x1b[27u", // Kitty Esc
    "\x1b[99;5u", // Kitty Ctrl+C
    "\r",
    "a",
    "/clear",
  ]) {
    assert.equal(isTerminalAutoReplyBytes(bytes(seq)), false, `expected user input: ${JSON.stringify(seq)}`);
  }
});
