import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import ts from "typescript";

const js = ts.transpileModule(
  readFileSync(new URL("../src/cliTurnsAdapter.ts", import.meta.url), "utf8"),
  { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS } },
).outputText;
const mod = { exports: {} };
const CLI_TURN_ITEM_STRIDE = 100_000;
const requireStub = (id) => {
  if (id === "./agyTerminalPrompt") {
    return {
      CLI_TURN_ITEM_STRIDE,
      cliTurnUserItemId: (turnIndex) => turnIndex * CLI_TURN_ITEM_STRIDE,
      cliTurnResponseItemId: (turnIndex, respIndex) => turnIndex * CLI_TURN_ITEM_STRIDE + 1 + respIndex,
    };
  }
  throw new Error(`Unexpected import: ${id}`);
};
new Function("exports", "module", "require", js)(mod.exports, mod, requireStub);
const { cliTurnsToGroups, partitionCliTurnAsks } = mod.exports;

test("cliTurnsToGroups converts finished turn with process items, tokens, and image URIs", () => {
  const groups = cliTurnsToGroups(
    [
      {
        index: 1,
        prompt: "检查登录逻辑",
        images: ["D:\\code\\demo\\shot.png"],
        promptTimestamp: 1_700_000_000_000,
        response: "已修复登录状态刷新问题。",
        responses: [
          {
            stepIndex: 0,
            text: "已修复登录状态刷新问题。",
            timestamp: 1_700_000_004_500,
            model: "claude-sonnet-4-6",
          },
        ],
        responseTimestamp: 1_700_000_004_500,
        model: "claude-sonnet-4-6",
        processItems: [
          {
            id: "t1",
            itemType: "thought",
            title: "先读取 auth.ts 确认状态流转",
            status: "completed",
          },
          {
            id: "c1",
            itemType: "tool",
            kind: "read",
            title: "Read auth.ts",
            status: "completed",
            durationMs: 120,
            locations: [{ path: "D:\\code\\demo\\src\\auth.ts", line: 42 }],
          },
        ],
        inputTokens: 2000,
        outputTokens: 800,
        cacheReadTokens: 1200,
      },
    ],
    { running: false, phase: "idle" },
  );

  assert.equal(groups.length, 1);
  const g = groups[0];
  assert.equal(g.user.text, "检查登录逻辑");
  assert.equal(g.user.id, 1 * CLI_TURN_ITEM_STRIDE);
  assert.equal(g.user.images[0].uri, "file:///D:/code/demo/shot.png");
  assert.equal(g.body.length, 3); // thought + tool + assistant
  assert.equal(g.body[0].type, "thought");
  assert.equal(g.body[0].text, "先读取 auth.ts 确认状态流转");
  assert.equal(g.body[1].type, "tool");
  assert.equal(g.body[1].kind, "read");
  assert.equal(g.body[1].locations[0].path, "D:\\code\\demo\\src\\auth.ts");
  assert.equal(g.body[1].rawOutput.durationMs, 120);
  assert.equal(g.body[2].type, "assistant");
  assert.equal(g.body[2].text, "已修复登录状态刷新问题。");
  assert.ok(g.turn, "finished turn should produce synthetic turn marker");
  assert.equal(g.turn.durationMs, 4500);
  assert.equal(g.turn.totalTokens, 4000);
  assert.equal(g.turn.actualModel, "claude-sonnet-4-6");
});

test("cliTurnsToGroups keeps last running turn open and streams in-flight process items", () => {
  const groups = cliTurnsToGroups(
    [
      {
        index: 1,
        prompt: "运行测试",
        promptTimestamp: 1_700_000_010_000,
        response: "",
        responses: [],
        processItems: [
          {
            id: "cmd-1",
            itemType: "tool",
            kind: "execute",
            title: "Run cargo test",
            status: "in_progress",
            inputPreview: "cargo test",
          },
        ],
      },
    ],
    { running: true, phase: "tool_use" },
  );

  assert.equal(groups.length, 1);
  assert.equal(groups[0].turn, undefined, "running tail turn must remain open for live progress");
  assert.equal(groups[0].body.length, 1);
  assert.equal(groups[0].body[0].type, "tool");
  assert.equal(groups[0].body[0].status, "in_progress");
  assert.equal(groups[0].body[0].rawInput, "cargo test");
});

test("cliTurnsToGroups shows thinking placeholder when running turn has no items yet", () => {
  const groups = cliTurnsToGroups(
    [
      {
        index: 1,
        prompt: "规划重构",
        promptTimestamp: 1_700_000_020_000,
        response: "",
        responses: [],
      },
    ],
    { running: true, phase: "working" },
  );

  assert.equal(groups.length, 1);
  assert.equal(groups[0].turn, undefined);
  assert.equal(groups[0].body.length, 1);
  assert.equal(groups[0].body[0].type, "thought");
  assert.equal(groups[0].body[0].text, "思考中…");
});

test("cliTurnsToGroups preserves Group identity for unchanged turns and reuses array when identical", () => {
  const baseTurns = [
    {
      index: 0,
      prompt: "第一轮",
      promptTimestamp: 1_700_000_000_000,
      response: "第一轮回答",
      responseTimestamp: 1_700_000_002_000,
      model: "gemini-4-neon",
    },
    {
      index: 1,
      prompt: "第二轮",
      promptTimestamp: 1_700_000_010_000,
      response: "第二轮回答",
      responseTimestamp: 1_700_000_012_000,
      model: "gemini-4-neon",
    },
  ];
  const first = cliTurnsToGroups(structuredClone(baseTurns), { running: false, phase: null });
  const sameAfterPhaseIdle = cliTurnsToGroups(structuredClone(baseTurns), { running: false, phase: "idle" }, first);
  assert.equal(sameAfterPhaseIdle, first, "unchanged turns across null->idle must reuse exact prev array");

  const extended = [
    ...structuredClone(baseTurns),
    {
      index: 2,
      prompt: "第三轮",
      promptTimestamp: 1_700_000_020_000,
      response: "",
      responses: [],
    },
  ];
  const next = cliTurnsToGroups(extended, { running: true, phase: "working" }, first);
  assert.equal(next.length, 3);
  assert.equal(next[0], first[0], "historical turn 0 must keep exact object reference");
  assert.equal(next[1], first[1], "historical turn 1 must keep exact object reference");
  assert.notEqual(next[2], undefined);
});

test("partitionCliTurnAsks keeps answered multi-question card above post-ask conclusion while keeping pending or later asks at bottom", () => {
  const pendingAsk = {
    id: "8",
    stepIndex: 8,
    status: "pending",
    questions: [
      { question: "传参方式？", options: ["CLI 参数", "配置文件"], isMultiSelect: false },
      { question: "目录位置？", options: ["仅创建在 ~/.nova/skills/sql-picker"], isMultiSelect: false },
      { question: "提取策略？", options: ["(Recommended) 查 CLS refer 字段"], isMultiSelect: false },
    ],
  };

  // 1. Pending ask stays at the bottom (afterConclusion).
  const whilePending = partitionCliTurnAsks({
    asks: [pendingAsk],
    responses: [],
  });
  assert.equal(whilePending.beforeConclusion.length, 0);
  assert.deepEqual(whilePending.afterConclusion.map((a) => a.id), ["8"]);

  // 2. First question answered manually + remaining questions answered, followed by CLI conclusion at step 14:
  //    resolved ask must sit in beforeConclusion so step 14 response renders below the answered card.
  const answeredAsk = {
    ...pendingAsk,
    status: "answered",
    questions: [
      { ...pendingAsk.questions[0], answers: ["看看skill的规范是用什么"] },
      { ...pendingAsk.questions[1], answers: ["仅创建在 ~/.nova/skills/sql-picker"] },
      { ...pendingAsk.questions[2], answers: ["(Recommended) 查 CLS refer 字段"] },
    ],
  };
  const afterReply = partitionCliTurnAsks({
    asks: [answeredAsk],
    responses: [
      {
        stepIndex: 14,
        text: "你希望参数用哪种方式：\n1. CLI 参数 + 可选 config.json（推荐）\n2. 纯 CLI 参数",
      },
    ],
  });
  assert.deepEqual(afterReply.beforeConclusion.map((a) => a.id), ["8"]);
  assert.equal(afterReply.afterConclusion.length, 0);

  // 3. Multi-ask turn: earlier answered ask (step 4) precedes response (step 6), while a later cancelled/pending ask (step 9) stays after it.
  const laterCancelled = { ...pendingAsk, id: "9", stepIndex: 9, status: "cancelled" };
  const multiAsk = partitionCliTurnAsks({
    asks: [{ ...answeredAsk, id: "4", stepIndex: 4 }, laterCancelled],
    responses: [{ stepIndex: 6, text: "阶段说明" }],
  });
  assert.deepEqual(multiAsk.beforeConclusion.map((a) => a.id), ["4"]);
  assert.deepEqual(multiAsk.afterConclusion.map((a) => a.id), ["9"]);
});
