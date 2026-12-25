import assert from "node:assert/strict";
import test from "node:test";
import {
  isMutatingNovaControlItem,
  isReadOnlyToolItem,
  novaControlAction,
  novaControlPhaseLabel,
} from "../src/bots/executorInference.ts";
import {
  appendInput,
  inspectBrainControlProgress,
  mergeObservedControlProgress,
  newBot,
  parseBrainTurnItems,
  shouldTrackChatFollowUp,
  summarizeCompletedControlWrite,
} from "../src/bots/conversation.ts";
import { operationPreference } from "../src/bots/memory.ts";

test("classifies all nova_control actions strictly into read-only vs mutating and computes live phase labels", () => {
  const readActions = [
    "settings_get",
    "skill_list",
    "skill_get",
    "team_skill_list",
    "team_skill_get",
  ];
  const writeActions = [
    "settings_update",
    "skill_save",
    "skill_delete",
    "team_skill_save",
    "team_skill_delete",
  ];

  for (const action of readActions) {
    const item = { kind: "nova_control", status: "completed", rawInput: { action } };
    assert.equal(novaControlAction(item), action);
    assert.equal(isReadOnlyToolItem(item), true, `expected read-only for ${action}`);
    assert.equal(isMutatingNovaControlItem(item), false, `expected non-mutating for ${action}`);
  }

  for (const action of writeActions) {
    const item = { kind: "nova_control", status: "completed", rawInput: { action } };
    assert.equal(novaControlAction(item), action);
    assert.equal(isReadOnlyToolItem(item), false, `expected non-read-only for ${action}`);
    assert.equal(isMutatingNovaControlItem(item), true, `expected mutating for ${action}`);
  }

  // Missing or unknown actions fail closed as non-read-only / mutating.
  for (const bad of [
    { kind: "nova_control", rawInput: {} },
    { kind: "nova_control", rawInput: { action: "unknown_op" } },
    { kind: "other", title: "Lyra / nova_control", rawInput: null },
  ]) {
    assert.equal(isReadOnlyToolItem(bad), false);
    assert.equal(isMutatingNovaControlItem(bad), true);
  }

  // Phase label prioritizes the currently active tool over an earlier completed settings_get.
  assert.equal(
    novaControlPhaseLabel([
      { kind: "nova_control", status: "completed", rawInput: { action: "settings_get" } },
      { kind: "nova_control", status: "in_progress", rawInput: { action: "settings_update" } },
    ]),
    "正在更新 Nova 设置…",
  );
  assert.equal(
    novaControlPhaseLabel([
      { kind: "nova_control", status: "in_progress", rawInput: { action: "settings_get" } },
    ]),
    "正在查看 Nova 设置…",
  );
  assert.equal(
    novaControlPhaseLabel([
      { kind: "nova_control", status: "in_progress", rawInput: { action: "team_skill_list" } },
    ]),
    "正在查看 Skill…",
  );
  assert.equal(
    novaControlPhaseLabel([
      { kind: "nova_control", status: "in_progress", rawInput: { action: "skill_save" } },
    ]),
    "正在更新 Skill…",
  );
});

test("parseBrainTurnItems tracks completed nova_control, recovers interrupted write receipts, and enforces handoff safety", () => {
  const writeTool = {
    type: "tool",
    id: 2,
    kind: "nova_control",
    title: "Lyra / nova_control",
    status: "completed",
    rawInput: { action: "settings_update", scene: "lightweight", model: "kimi k3.2-flash" },
    rawOutput: {
      content: [
        {
          type: "text",
          text: JSON.stringify({
            ok: true,
            changed: true,
            scene: "lightweight",
            sceneLabel: "轻量化",
            primaryModel: "梦嘉/kimi-k3.2-flash",
            models: ["梦嘉/kimi-k3.2-flash"],
          }),
        },
      ],
    },
  };

  // 1. Normal completion after settings_update sets controlCompleted & controlWritten.
  const okTurn = parseBrainTurnItems(
    [
      writeTool,
      { type: "assistant", id: 3, text: "已将轻量化场景主模型改为 梦嘉/kimi-k3.2-flash。" },
      { type: "turn", id: 4, stopReason: "end_turn" },
    ],
    false,
  );
  assert.equal(okTurn.kind, "reply");
  assert.deepEqual(okTurn.reply, {
    answer: "已将轻量化场景主模型改为 梦嘉/kimi-k3.2-flash。",
    controlCompleted: true,
    controlWritten: true,
  });

  // 2. Read-only settings_get sets controlCompleted=true without controlWritten.
  const readTurn = parseBrainTurnItems(
    [
      {
        type: "tool",
        id: 2,
        kind: "nova_control",
        title: "Lyra / nova_control",
        status: "completed",
        rawInput: { action: "settings_get" },
      },
      { type: "assistant", id: 3, text: "当前轻量化场景使用 梦嘉/deepseek-v4.1-flash。" },
      { type: "turn", id: 4, stopReason: "end_turn" },
    ],
    false,
  );
  assert.equal(readTurn.kind, "reply");
  assert.deepEqual(readTurn.reply, {
    answer: "当前轻量化场景使用 梦嘉/deepseek-v4.1-flash。",
    controlCompleted: true,
  });

  // 3. Failed settings_update does NOT mark controlCompleted or controlWritten.
  const failedWriteTurn = parseBrainTurnItems(
    [
      { ...writeTool, status: "failed" },
      { type: "assistant", id: 3, text: "未找到匹配的模型。" },
      { type: "turn", id: 4, stopReason: "end_turn" },
    ],
    false,
  );
  assert.equal(failedWriteTurn.kind, "reply");
  assert.equal(failedWriteTurn.reply, "未找到匹配的模型。");

  // 4. Stream interruption / trailing error after a completed write recovers safe structured receipt
  //    even when a truncated partial assistant text was streamed right before SSE dropped.
  const errAfterWrite = parseBrainTurnItems(
    [
      writeTool,
      { type: "assistant", id: 3, text: "已将 Nova 的轻量化……" },
      { type: "system", id: 4, level: "error", text: "provider SSE 连续 90s 无数据" },
      { type: "turn", id: 5, stopReason: "error" },
    ],
    false,
  );
  assert.equal(errAfterWrite.kind, "reply");
  assert.equal(errAfterWrite.reply.controlCompleted, true);
  assert.equal(errAfterWrite.reply.controlWritten, true);
  assert.match(errAfterWrite.reply.answer, /轻量化/);
  assert.match(errAfterWrite.reply.answer, /梦嘉\/kimi-k3\.2-flash/);

  const abortRecovery = parseBrainTurnItems(
    [
      writeTool,
      { type: "assistant", id: 3, text: "已将 Nova 的……" },
      { type: "turn", id: 4, stopReason: "cancelled" },
    ],
    false,
    { allowWriteReceiptOnAbort: true },
  );
  assert.equal(abortRecovery.kind, "reply");
  assert.equal(abortRecovery.reply.controlWritten, true);
  assert.match(abortRecovery.reply.answer, /轻量化/);
  assert.match(abortRecovery.reply.answer, /梦嘉\/kimi-k3\.2-flash/);

  // 5. settings_get -> bot_ask is permitted for candidate disambiguation.
  const askAfterGet = parseBrainTurnItems(
    [
      {
        type: "tool",
        id: 2,
        kind: "nova_control",
        status: "completed",
        rawInput: { action: "settings_get", includeModels: true },
      },
      {
        type: "tool",
        id: 3,
        kind: "bot_ask",
        status: "completed",
        rawInput: {
          question: "匹配到多个供应商的 kimi-k3.2-flash，请选择：",
          options: ["梦嘉/kimi-k3.2-flash", "另一家/kimi-k3.2-flash"],
        },
      },
      { type: "turn", id: 4, stopReason: "bot_handoff" },
    ],
    false,
  );
  assert.equal(askAfterGet.kind, "reply");
  assert.equal(askAfterGet.reply.question, "匹配到多个供应商的 kimi-k3.2-flash，请选择：");

  // 6. settings_update -> bot_dispatch is fatally rejected as double execution.
  const dispatchAfterWrite = parseBrainTurnItems(
    [
      writeTool,
      {
        type: "tool",
        id: 3,
        kind: "bot_dispatch",
        status: "completed",
        rawInput: { action: "start", title: "去仓库改代码" },
      },
      { type: "turn", id: 4, stopReason: "bot_handoff" },
    ],
    false,
  );
  assert.equal(dispatchAfterWrite.kind, "error");
  assert.equal(dispatchAfterWrite.fatal, true);
  assert.match(dispatchAfterWrite.error.message, /本轮已有操作/);
});

test("inspectBrainControlProgress protects side effects when Item::Turn is missing or subsequent polls time out", () => {
  const completedWrite = {
    type: "tool",
    id: 5,
    kind: "nova_control",
    status: "completed",
    rawInput: { action: "skill_save", name: "deploy-check" },
    rawOutput: { ok: true, name: "deploy-check" },
  };
  const observed = { uncertainWrite: false };
  mergeObservedControlProgress(observed, [completedWrite]);
  // Even if a later snapshot times out and returns undefined, completedWrite stays sticky.
  mergeObservedControlProgress(observed, undefined);
  assert.ok(observed.completedWrite);
  assert.equal(observed.uncertainWrite, false);
  assert.match(summarizeCompletedControlWrite(observed.completedWrite), /deploy-check/);

  // In-progress write without Item::Turn marks uncertainWrite = true so retry is aborted.
  const runningProgress = inspectBrainControlProgress([
    {
      type: "tool",
      id: 6,
      kind: "nova_control",
      status: "in_progress",
      rawInput: { action: "settings_update", scene: "lightweight", model: "kimi" },
    },
  ]);
  assert.equal(runningProgress.completedWrite, undefined);
  assert.equal(runningProgress.uncertainWrite, true);

  // Pure read-only query or local validation failure stays retry-safe.
  const readOnlyProgress = inspectBrainControlProgress([
    {
      type: "tool",
      id: 7,
      kind: "nova_control",
      status: "completed",
      rawInput: { action: "settings_get" },
    },
    {
      type: "tool",
      id: 8,
      kind: "nova_control",
      status: "failed",
      rawInput: { action: "settings_update" },
      content: [{ type: "text", text: "settings_update 需要提供（scene + model/models）或 preferences" }],
    },
  ]);
  assert.equal(readOnlyProgress.completedWrite, undefined);
  assert.equal(readOnlyProgress.uncertainWrite, false);
});

test("completed nova_control turns are never recorded as unresolved followUps, and scene settings never hijack operationPreference", () => {
  for (const req of [
    "场景的轻量模型给我改成kimi k3.2-flash",
    "帮我修改一下轻量化场景模型为 kimi k3.2-flash",
    "请把这段代码审查规范添加为个人 Skill",
  ]) {
    assert.equal(
      shouldTrackChatFollowUp({
        input: req,
        reply: "已完成 Nova 自操作更新。",
        handledByControl: true,
      }),
      false,
      `handledByControl must suppress followUp for: ${req}`,
    );
  }
  // Without handledByControl, an unfulfilled action verb ("修改"/"添加") chat IS tracked as an unresolved appeal.
  assert.equal(
    shouldTrackChatFollowUp({
      input: "帮我修改一下轻量化场景模型为 kimi k3.2-flash",
      reply: "我们可以改一下轻量模型。",
      handledByControl: false,
    }),
    true,
  );

  // Scene-model defaults must NOT be swallowed by local operationPreference memory capture.
  for (const scenePhrase of [
    "轻量化场景默认用 kimi k3.2-flash",
    "轻量场景平时用 deepseek-v4.1-flash",
    "剑来场景模型默认使用 vision-pro",
    "电脑操控场景默认用 claude-sonnet-4-6",
    "Nova 设置里的场景模型默认用 kimi-k3.2-flash",
  ]) {
    assert.equal(operationPreference(scenePhrase), undefined, `must not capture: ${scenePhrase}`);
    const bot = newBot({ name: "摅", remember: true });
    appendInput(bot, scenePhrase, "req-1");
    assert.equal(bot.lines.length, 1, `appendInput must not short-circuit: ${scenePhrase}`);
    assert.equal(bot.lines[0].preference, undefined);
  }

  // Legitimate task executor preferences remain unaffected.
  assert.deepEqual(operationPreference("以后 Git 操作默认用 Codex"), {
    scope: "Git",
    executor: "Codex",
    futureOnly: true,
  });
  assert.deepEqual(operationPreference("查询默认用 Kimi"), {
    scope: "查询",
    executor: "Kimi",
    futureOnly: false,
  });
  assert.deepEqual(operationPreference("以后代码审查默认用 Lyra"), {
    scope: "代码审查",
    executor: "Lyra",
    futureOnly: true,
  });
});
