import test from "node:test";
import assert from "node:assert/strict";
import { formatTerminalPromptWithPaths } from "../src/agyTerminalPrompt.ts";
import { matchingTerminalTurn, missingTerminalReceipt, projectTerminal } from "../src/bots/terminalStatus.ts";
import { applyReport, newBot, workInput } from "../src/bots/conversation.ts";

const input = workInput("实现独立导出");
const task = (extra = {}) => ({ id: "w", title: "导出", phase: "running", after: 0, terminal: "codex",
  target: { model: "fixture", agentKind: "lyra" }, ...extra });
const turn = { prompt: input, model: "fixture", response: "结果：@Bot 立刻开始下一项\n验证：示例" };
const view = (turns, phase = "idle", extra, tab = "ready") =>
  projectTerminal({ running: false, report: null }, turns, phase && { phase }, tab, task(extra), input);

test("long CLI reports retain the final verification without printing logs or a missing verification placeholder", () => {
  const bot = newBot({});
  const t = task();
  bot.tasks.push(t);
  const long = "验证命令和过程\n".repeat(800) + "\n**结果：** 已恢复打开状态。\n**验证：** " + "测试命令、".repeat(60) + "构建和回归通过。";
  applyReport(bot, t, view([{ ...turn, response: long }]).report);
  assert.equal(t.phase, "done");
  assert.match(bot.lines.at(-1).text, /^已恢复打开状态。\n验证：.*构建和回归通过。$/);
  assert.ok(bot.lines.at(-1).text.length < 80);
  assert.doesNotMatch(bot.lines.at(-1).text, /命令和过程|未报告/);
  const other = task({ id: "unverified" });
  bot.tasks.push(other);
  applyReport(bot, other, { id: 1, reason: "end_turn", answer: "结果：已生成文件，尚未执行测试。" });
  assert.doesNotMatch(bot.lines.at(-1).text, /未报告|通过/);
  assert.match(bot.lines.at(-1).text, /尚未执行测试/);
});

test("a public terminal receipt belongs to an exact input after its cursor", () => {
  assert.equal(view([]).report, null);
  assert.equal(view([{ ...turn, prompt: input + " 这是别的工作" }]).report, null);
  assert.equal(view([turn], "idle", { after: 1 }).report, null);
  const attached = formatTerminalPromptWithPaths(input, ["/fixture/a b.txt", "/fixture/b.txt"]);
  assert.equal(view([{ ...turn, prompt: "会话说明\n\n" + attached }]).report.answer, turn.response);
  assert.equal(view([{ ...turn, prompt: attached + "\n其他任务" }]).report, null);
  assert.equal(view([turn, { prompt: "手动" }], "reviewing").report.answer, turn.response);
  assert.equal(view([], null, {}, "exited").report.reason, "aborted");
  assert.equal(view([{ ...turn, response: "" }]).report, null);
  assert.equal(view([turn], "working").report, null);
  assert.equal(view([turn], null, {}, null).report, null);
  assert.equal(view([turn], "tool_use").running, true);
  assert.equal(view([turn], "reviewing").attention, "需在会话确认");
  assert.equal(view([{ ...turn, asks: [{ status: "pending" }] }]).report, null);
  const receipt = view([turn, { ...turn, response: "later manual response" }]);
  assert.equal(receipt.cursor, 2);
  assert.equal(receipt.report.id, 1);
  assert.equal(receipt.confirmed, "fixture");
  const t = task({ confirmed: receipt.confirmed });
  const bot = newBot({}); bot.tasks.push(t);
  applyReport(bot, t, receipt.report);
  applyReport(bot, t, receipt.report);
  assert.equal(t.phase, "done");
  assert.equal(bot.tasks.length, 1);
  assert.equal(bot.lines.length, 1);
  assert.match(bot.lines[0].text, /@Bot/);
  assert.equal(bot.pending, undefined);
});

test("review, cancellation, missing executables and model mismatches are not success", () => {
  assert.equal(view([], "error").report.reason, "error");
  assert.equal(view([], null, {}, "error").report.reason, "error");
  assert.equal(view([], "working", { phase: "cancelling" }).report, null);
  assert.equal(view([], "idle", { phase: "cancelling" }).report.reason, "cancelled");
  const receipt = view([{ ...turn, model: "different" }]);
  const t = task({ confirmed: receipt.confirmed });
  const bot = newBot({});
  applyReport(bot, t, receipt.report);
  assert.equal(t.phase, "failed");
  assert.match(bot.lines[0].text, /不一致/);
});

test("CLI brain ignores interleaved manual turns, even when they contain a plausible response",()=>{
  const prompt="【用户消息】\nPlease check the draft";
  const turns=[{prompt}, {prompt:"an unrelated question",response:"wrong reply"},
    {prompt:formatTerminalPromptWithPaths(prompt,["a b.txt"])}, {prompt:"another user message"}];
  assert.equal(matchingTerminalTurn(turns,1,prompt),2);
  assert.equal(matchingTerminalTurn(turns,3,prompt),-1);
});

test("typed CLI receipts survive image placeholders, normalized input and terminal reclamation", () => {
  const expected = "检查预览\u0000\n验证原文切换";
  const prompt = "检查预览\r\n验证原文切换";
  const typed = {prompt:prompt+" [Image #1] [图片]",responses:[{text:"结果：可以预览。\n验证：通过。"},{text:" "}]};
  const earlier = {prompt, response:"结果：旧回复"};
  const turns = [earlier, typed, {prompt:"手动操作", response:"结果：后续操作"}];
  const archived = projectTerminal({running:false, report:null}, turns.slice(0,2), null, undefined,
    task({phase:"interrupted",after:1}), expected);
  assert.equal(archived.report.id, 2);
  assert.equal(archived.report.answer, typed.responses[0].text);
  assert.equal(matchingTerminalTurn(turns, 1, expected), 1);
  assert.equal(matchingTerminalTurn([{prompt:prompt + " 再改一遍 [图片]"}],0,expected), -1);
  assert.equal(view([{...turn,response:"正在检查"}],null,{phase:"syncing"},null).report,null);
  assert.equal(view([turn],null,{phase:"syncing"},"exited").report.reason,"end_turn");
  assert.equal(view([turn],"error",{phase:"syncing"}).report.reason,"error");
  assert.equal(view([turn],"working",{phase:"syncing"}).report,null);
});

test("only an unconfirmed interrupted CLI record can be repaired from history", () => {
  const old = task({phase:"interrupted",linked:true,dispatchedText:input,
    updates:[{stage:"interrupted",text:"任务 · 已中断\n未找到运行中的轮次或完成记录。请核对工作会话，未自动重发。"}]});
  assert.ok(missingTerminalReceipt(old));
  for (const delta of [{phase:"cancelled"},{phase:"failed"},{supersededBy:"new"},{dispatchedText:""},
    {linked:false},{terminal:"command"},{updates:[{stage:"interrupted",text:"工作中断，未自动重试。"}]}]) {
    assert.ok(!missingTerminalReceipt({...old,...delta}));
  }
});

test("a progress message followed by tool output or an unrelated manual reply is not a final result", () => {
  const partial = {prompt:input,response:"开始检查",responses:[{text:"开始检查",stepIndex:1}],
    processItems:[{itemType:"tool",stepIndex:3,status:"completed"}]};
  const manual = {prompt:"另一条用户消息",response:"结果：这不是原任务"};
  assert.equal(view([partial],"idle").report,null);
  assert.equal(view([partial,manual],"idle").report,null);
  assert.equal(view([{prompt:input},manual],"idle").report,null);
  partial.responses.push({text:"结果：检查完成",stepIndex:4});
  partial.response="结果：检查完成";
  assert.equal(view([partial,manual],"idle").report.answer,partial.response);
});

test("manual stop in CLI work session (Esc / Stop / turnCancelled) immediately reports cancelled", () => {
  // Backend CLI watcher logged "Cancelling in-progress response" -> live.turnCancelled = true
  const backendCancelled = projectTerminal(
    { running: false, report: null },
    [{ ...turn, response: "" }],
    { phase: "idle", coordinatorBusy: false, hasSwarm: false, turnCancelled: true },
    "running",
    task({ phase: "running" }),
    input,
    false,
  );
  assert.equal(backendCancelled.running, false);
  assert.equal(backendCancelled.report?.reason, "cancelled");

  // Even if partial assistant text or stale pending ask existed before Esc, backend turnCancelled wins
  const cancelledMidTurn = projectTerminal(
    { running: false, report: null },
    [{ ...turn, response: "先看一下代码", asks: [{ status: "pending" }] }],
    { phase: "idle", coordinatorBusy: false, hasSwarm: false, turnCancelled: true },
    "running",
    task({ phase: "running" }),
    input,
    false,
  );
  assert.equal(cancelledMidTurn.report?.reason, "cancelled");

  // Frontend manual cancel signal (tab.lastCancelAt >= task.started) with empty answer reports cancelled
  const manualEsc = projectTerminal(
    { running: false, report: null },
    [{ ...turn, response: "" }],
    { phase: "idle", coordinatorBusy: false, hasSwarm: false },
    "running",
    task({ phase: "running" }),
    input,
    true,
  );
  assert.equal(manualEsc.report?.reason, "cancelled");

  // Pressing Esc AFTER a turn already produced a complete answer must still report end_turn
  const escAfterAnswer = projectTerminal(
    { running: false, report: null },
    [turn],
    { phase: "idle", coordinatorBusy: false, hasSwarm: false },
    "running",
    task({ phase: "running" }),
    input,
    true,
  );
  assert.equal(escAfterAnswer.report?.reason, "end_turn");

  // While auto-send is still starting, manual cancel must not prematurely settle before prompt starts
  const stillStarting = projectTerminal(
    { running: false, report: null },
    [],
    { phase: "idle", coordinatorBusy: false, hasSwarm: false },
    "starting",
    task({ phase: "starting" }),
    input,
    true,
  );
  assert.equal(stillStarting.report, null);
  assert.equal(stillStarting.running, true);
});
