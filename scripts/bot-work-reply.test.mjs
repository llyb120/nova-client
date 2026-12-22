import test from "node:test";
import assert from "node:assert/strict";
import { applyReport, buildDependencyContext, line, newBot, workInput } from "../src/bots/conversation.ts";

const question = "看下 release 最近修复的这个问题是何时引入的，之前是正常的";
function receive(answer, options = {}) {
  const bot = newBot({ name: "助手", remember: false });
  const task = { id: "worker", title: options.title || "调查变更记录", phase: "running", after: 0, linked: true,
    started: Date.now(), request: "original", background: options.background ?? true, target: { agentKind: "lyra", model: "test" } };
  bot.tasks.push(task);
  if (!options.paged) line(bot, "user", options.question ?? question, undefined, task.request);
  if (options.delayed) line(bot, "user", "再解释一下实现原理");
  applyReport(bot, task, { id: 1, reason: "end_turn", answer });
  return { bot, task, reply: bot.lines.at(-1), text: bot.lines.at(-1).text };
}

test("answer the original question even if a newer user turn asks for a different detail", () => {
  const answer = [
    "结论：查询先按行编号，导致同一条记录占多个名次。",
    "原因：窗口函数使用了错误的分组。",
    "修复时间：2026-12-20。",
    "引入时间：2026-11-03，提交 `ab12cd3` 首次让重复记录进入榜单。",
    "限制：没有线上发布时间记录。",
  ].join("\n");
  const { bot, task, reply, text } = receive(answer, { delayed: true });
  assert.match(text, /^[^\n]*2026-11-03.*ab12cd3/);
  assert.match(text, /没有线上发布时间记录/);
  assert.doesNotMatch(text, /按行编号|窗口函数|12-20|…/);
  assert.equal(reply.replyTo.id, "original");
  assert.equal(task.lastReceipt.result, text);
  assert.match(buildDependencyContext(bot, [task]), /窗口函数/);
});

test("a lower bound and a fix date are not an introduction date", () => {
  const { text } = receive([
    "结论：编号之前没有去重。",
    "修复于 12 月 20 日。",
    "限制：仅能确认 11 月 3 日的 `ab12cd3` 已经存在这个问题。无法确定首次引入时间。",
  ].join("\n"));
  assert.match(text, /^[^\n]*(?:无法|不能|不确定)/);
  assert.match(text, /11 月 3 日.*ab12cd3/);
  assert.doesNotMatch(text, /12 月 20 日|没有去重|…/);
});

test("never substitute a fix or implementation for missing evidence, or slice a caveat mid-thought", () => {
  const { text } = receive("结论：重复计数导致显示异常。\n结果：12 月 20 日在 release 修复。\n限制：" +
    "历史数据没有保留，".repeat(25) + "因此无法判断首次引入的日期。");
  assert.match(text, /无法|不能/);
  assert.match(text, /引入/);
  assert.doesNotMatch(text, /重复计数|12 月 20 日|…/);
  assert.ok(text.length < 120);
  assert.match(receive("结果：2026-12-20 修复了排序。").text, /(?:不能|无法).*引入/);
});

test("recover the relevant event from a timeline without confusing branch entry and original commit", () => {
  const report = [
    "## 排查记录", "| 事件 | 时间 | 变更 |", "|---|---|---|",
    "| 修复 | 12 月 20 日 | ccccccc |", "| 首次引入 | 11 月 3 日 | aaaaaaa |",
    "| 合入 release | 11 月 6 日 | bbbbbbb |",
  ].join("\n");
  const { text } = receive(report, { paged: true, title: "追溯回归引入时间" });
  assert.match(text, /首次引入.*11 月 3 日.*aaaaaaa/);
  assert.match(text, /合入 release.*11 月 6 日.*bbbbbbb/);
  assert.doesNotMatch(text, /12 月 20 日|\||ccccccc/);
});

test("prefer the worker's short answer block to unrelated headings further down", () => {
  const { text } = receive([
    "## 结论", "主要瓶颈在图片加载，首屏慢了 1.2 秒。", "要点：只有首次打开受影响。", "",
    "## 试验明细", "结果：脚本退出码 0。", "原因：脚本没有异常。",
  ].join("\n"), { question: "为什么今天首屏慢？" });
  assert.equal(text, "主要瓶颈在图片加载，首屏慢了 1.2 秒。\n只有首次打开受影响。");
});

test("preserve complete answers, confidence and negative evidence on either work path", () => {
  const lead = "问题于 11 月 3 日由 `ab12cd3` 引入，11 月 6 日进入 release。";
  for (const background of [true, false]) {
    const { text } = receive("结论：" + lead + "\n原因：排序没有去重。\n限制：未验证生产数据。", { background });
    assert.ok(text.startsWith(lead));
    assert.match(text, /未验证生产数据/);
    assert.doesNotMatch(text, /排序没有去重/);
  }
  assert.doesNotMatch(receive("结论：12 月 20 日已修复。", { question: "引入的问题是什么时候修好的？" }).text, /无法确认/);
  assert.doesNotMatch(receive("结论：12 月 20 日已修复。", { question: "切换的时候有点抖，修复一下", background: false }).text, /引入/);
  assert.doesNotMatch(receive("失败：读取超时").text, /引入/);
  assert.doesNotMatch(receive("<think>11 月 3 日首次引入</think>\n结论：记录缺失。").text, /11 月/);
  assert.match(workInput(question, undefined, undefined, true), /引入时间.*修复时间/);
});

test("keep the earliest known code state, missing evidence and exact identifiers together", () => {
  const report = [
    "结论：排名前没有过滤重复项。",
    "限制：只能确认从 `abc1234` 起，就已经没有去重。无法确认首次引入时间。更早的历史已丢失。",
  ].join("\n");
  const { text } = receive(report);
  assert.match(text, /^无法确认首次引入时间。/);
  assert.match(text, /abc1234/);
  assert.match(text, /更早的历史已丢失/);
  assert.equal(text.match(/无法确认/g).length, 1);
  assert.doesNotMatch(text, /没有过滤/);
  assert.match(receive("结论：没有足够记录。\n限制：token=synthetic").text, /已隐藏/);
  assert.doesNotMatch(receive("结论：没有找到对应提交。", { question: "是 11 月 3 日引入的吗，何时引入？" }).text, /11 月/);
});

test("a query can still use a table total or a qualification outside a generic summary", () => {
  const { text } = receive("结论：所有仓库已统计。\n\n| 仓库 | 次数 |\n| --- | --- |\n| 合计 | 19 |\n限制：只统计了本地记录。", { question: "总计多少次提交？" });
  assert.match(text, /19/);
  assert.match(text, /只统计了本地记录/);
  assert.doesNotMatch(text, /\|/);
  const { text: explanation } = receive("结论：入口改到左上角了。\n\n## 技术记录\n原因：迁移路由。\n结果：构建通过。", { question: "入口在哪里？" });
  assert.equal(explanation, "入口改到左上角了。");
});
