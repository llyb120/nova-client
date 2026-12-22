import assert from "node:assert/strict";
import test from "node:test";
import { clarificationBrief, readClarification } from "../src/bots/clarification.ts";
import { questionForm } from "../src/bots/conversation.ts";
import { clarificationReference, isExecutorClarificationChoice } from "../src/bots/routing.ts";

const request = { id: "export", role: "user", text: "导出报告" };
const question = {
  id: "format", role: "assistant", text: "要哪种格式？",
  askSource: request.id, askForm: questionForm(["CSV", "JSON"]),
};
const receipt = { id: "done", role: "assistant", text: "构建完成", topicTask: "build" };

test("a typed option answers the current request even after a background response", () => {
  const bot = { lines: [request, question, receipt] };
  assert.equal(clarificationReference(bot, "CSV")?.id, question.id);
  assert.equal(clarificationReference(bot, "先别导出 CSV"), undefined);
  assert.equal(clarificationReference({ lines: [question, receipt], lastHumanTurn: request }, "CSV")?.id, question.id);
});

test("later human turns expire implicit options while explicit references still win", () => {
  const next = { id: "focus", role: "user", text: "先看构建结果" };
  const bot = { lines: [request, question, next, receipt] };
  assert.equal(clarificationReference(bot, "CSV"), undefined);
  const reply = { kind: "message", id: question.id, role: "assistant", snippet: question.text };
  assert.equal(clarificationReference(bot, "CSV", reply), reply);
  const other = { kind: "task", id: "build", title: "构建" };
  assert.equal(clarificationReference({ lines: [request, question] }, "CSV", other), other);
});

test("a delayed question from another task and competing current options do not steal an answer", () => {
  const other = { ...question, id: "build-format", askSource: "build" };
  assert.equal(clarificationReference({ lines: [request, other] }, "CSV"), undefined);
  assert.equal(clarificationReference({ lines: [request, question, other] }, "CSV")?.id, question.id);
  const second = { ...question, id: "format-again" };
  assert.equal(clarificationReference({ lines: [request, question, second] }, "CSV"), undefined);
});

test("only a listed option on a locally marked executor card authorizes its dispatch shortcut", () => {
  const model = "用 Claude Sonnet";
  const general = { ...question, text: "你想了解哪种用法？", askForm: questionForm([model]) };
  const executor = { ...general, text: "本次派单使用哪个执行器？", askPurpose: "executor" };
  assert.equal(isExecutorClarificationChoice(general, model), false);
  assert.equal(isExecutorClarificationChoice(executor, model), true);
  for (const input of ["用 Claude Sonnet 再跑一次？", "不用 Claude Sonnet", "Claude Sonnet"]) {
    assert.equal(isExecutorClarificationChoice(executor, input), false, input);
  }
});

const replyTo = line => ({ kind: "message", role: "assistant", id: line.id, snippet: "" });
const csv = { id: "csv", role: "user", text: "CSV，第一列放日期", replyTo: replyTo(question) };
const encoding = { ...question, id: "encoding", text: "编码用什么？", askSource: csv.id };
const utf = { id: "utf", role: "user", text: "UTF-8", replyTo: replyTo(encoding) };
const header = { ...question, id: "header", text: "表头用什么语言？", askSource: utf.id };

test("each clarification round keeps the first request, prior answers in order and its own question", async () => {
  const lines = [request, question, { ...csv, attachmentCount: 1 }, receipt, encoding, utf, header];
  const read = async id => lines.find(line => line.id === id);
  const first = await readClarification(question, read);
  assert.deepEqual(first.clarification.answers, []);
  assert.equal(first.clarification.question, question.text);
  const { original, clarification } = await readClarification(header, read);
  assert.equal(original.id, request.id);
  assert.equal(clarification.request, request.text);
  assert.equal(clarification.hasAttachments, true);
  assert.deepEqual(clarification.answers, [
    { question: question.text, answer: csv.text },
    { question: encoding.text, answer: utf.text },
  ]);
  assert.equal(clarification.question, header.text);
  const brief = clarificationBrief(clarification, "确认列顺序");
  assert.match(brief, /导出报告[\s\S]*格式[\s\S]*CSV，第一列放日期[\s\S]*编码[\s\S]*UTF-8[\s\S]*表头/);
  assert.doesNotMatch(brief, /构建完成/);
});

test("clarification history omits private assistant facts and does not cross a different task", async () => {
  const lines = [{ ...request, privateContext: true }, { ...question, text: "某项私人记录" }, csv, encoding];
  const read = async id => lines.find(line => line.id === id);
  const { clarification } = await readClarification(encoding, read);
  assert.equal(clarification.request, request.text);
  assert.equal(clarification.answers[0].answer, csv.text);
  assert.doesNotMatch(JSON.stringify(clarification), /私人记录/);
  lines[1] = { ...question, topicTask: "other-task" };
  const different = await readClarification({ ...encoding, topicTask: "this-task" }, read);
  assert.equal(different.clarification.request, csv.text);
  assert.deepEqual(different.clarification.answers, []);
  lines[2] = { ...csv, text: "password=hidden" };
  const secret = await readClarification(encoding, read);
  assert.equal(secret.clarification.incomplete, true);
  assert.doesNotMatch(JSON.stringify(secret), /hidden/);
});

test("malformed cycles and very long chains have a bounded read count", async () => {
  const orphan = await readClarification(encoding, async id => id === csv.id ? csv : undefined);
  assert.equal(orphan.original, undefined);
  assert.equal(orphan.clarification.incomplete, true);
  const loop = { ...request, replyTo: replyTo(question) };
  let reads = 0;
  const circular = await readClarification(question, async id => {
    reads++;
    return id === request.id ? loop : question;
  });
  assert.equal(circular.original, undefined);
  assert.equal(circular.clarification.incomplete, true);
  assert.ok(reads <= 2);
  reads = 0;
  const tooLong = await readClarification({ ...question, id: "q0", askSource: "r0" }, async id => {
    reads++;
    const n = Number(id.slice(1));
    if (id.startsWith("r")) return { ...request, id, replyTo: replyTo({ id: "q" + (n + 1) }) };
    return { ...question, id, askSource: "r" + n };
  });
  assert.equal(tooLong.clarification.incomplete, true);
  assert.ok(reads <= 24);
});

test("the worker brief keeps each prior answer even when questions and the model summary are long", () => {
  const context = {
    request: "导出报告" + "文件说明".repeat(180),
    question: "最终确认" + "确认说明".repeat(90),
    answers: Array.from({ length: 6 }, (_, index) => ({
      question: "长问题".repeat(120),
      answer: "答复" + index + "补充说明".repeat(80),
    })),
  };
  const brief = clarificationBrief(context, "工作简报".repeat(300));
  assert.ok(brief.length <= 1200);
  assert.match(brief, /导出报告/);
  assert.match(brief, /最终确认/);
  for (let index = 0; index < context.answers.length; index++) assert.ok(brief.includes("答复" + index));
});
