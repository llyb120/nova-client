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
const { cliTurnsToGroups } = mod.exports;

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
