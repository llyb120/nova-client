import test from "node:test";
import assert from "node:assert/strict";
import { reviewable } from "../src/bots/projectReview.ts";
import { applyReport, buildDependencyContext, evaluateDependencies, exactDispatchedInput, guardWorkStatus, line, newBot, unconfirmWorkInput, workInput, workStatusLabel } from "../src/bots/conversation.ts";

function receive(answer, { background = true, delayed = false, question = "现在怎么样了？" } = {}) {
  const bot = newBot({ name: "助手", remember: false });
  const task = { id: "worker", title: "检查进度", phase: "running", after: 0, linked: true,
    started: Date.now(), request: "original", background, target: { agentKind: "lyra", model: "test" } };
  bot.tasks.push(task);
  line(bot, "user", question, undefined, task.request);
  if (delayed) line(bot, "user", "再解释一下实现原理");
  applyReport(bot, task, { id: 1, reason: "end_turn", answer });
  const reply = bot.lines.at(-1);
  return { bot, task, reply, text: reply.text };
}

test("the worker is asked to address the original user and keep details separate", () => {
  const input = "帮我看看，和昨天相比改善了吗？";
  const prompt = workInput(input, "只比较同一设备", undefined, true);
  assert.ok(prompt.includes(input));
  assert.match(prompt, /仅做只读调查.*答复：.*直接回答.*无法确定.*空一行/);
  assert.match(workInput(input), /结果：.*直接回答.*验证：.*限制：/);
});

test("late replies keep the whole answer with the original question and leave diagnostics in the session", () => {
  const message = "只同步了 18 个文件，还有 2 个没传完。\n等设备重新联网后才能继续。";
  const { bot, task, reply, text } = receive(
    "答复：" + message + "\n\n## 技术细节\n结果：扫描通过。\n原因：文件索引已建立。\n限制：最多显示 50 条日志。",
    { question: "文件都同步了吗？", delayed: true });
  assert.equal(text, message);
  assert.equal(reply.replyTo.id, "original");
  assert.equal(reply.replyTo.snippet, "文件都同步了吗？");
  assert.equal(task.lastReceipt.result, message);
  assert.match(buildDependencyContext(bot, [task]), /文件索引已建立/);
});

test("an incomplete finding, its basis and the missing evidence stay together", () => {
  const message = "暂时无法确认是否更快。今天平均耗时 2 秒，昨天没有可对比的记录。";
  for (const marker of ["**答复：** ", "## 答复\n\n", "答案：", "Answer: "]) {
    const { text } = receive(marker + message + "\n\n| 检查项 | 数量 |\n|---|---|\n| 合计 | 29 |\n结果：查询成功。",
      { question: "是不是快了 50%？" });
    assert.equal(text, message);
  }
});

test("a short plain-language answer is not overwritten by a later diagnostic verdict", () => {
  const message = "下载还没有结束。当前完成了 6 项，剩下 2 项。";
  assert.equal(receive(message + "\n\n## 执行记录\n结果：请求成功。").text, message);
  assert.equal(receive("答复：" + message + "\n结果：请求成功。").text, message);
  assert.equal(receive("已开始检查。\n\n答复：" + message + "\n\n结果：请求成功。").text, message);
});

test("legacy query summaries keep their own comparison and qualification", () => {
  const { text } = receive([
    "## 结论", "主要瓶颈在图片加载，首屏慢了 1.2 秒。", "要点：只有首次打开受影响。", "限制：仅测了桌面端。", "",
    "## 试验明细", "结果：脚本退出码 0。", "原因：脚本没有异常。", "限制：调试输出仅保留一周。",
  ].join("\n"));
  assert.equal(text, "主要瓶颈在图片加载，首屏慢了 1.2 秒。\n只有首次打开受影响。\n限制：仅测了桌面端。");
  const table = "| 设备 | 次数 |\n| --- | --- |\n| 合计 | 19 |\n限制：仅统计本地。";
  assert.match(receive("结论：检查完成。\n\n" + table).text, /合计 次数 19\n限制：仅统计本地。/);
});

test("delivery uses the final handoff without importing earlier attempts or tests", () => {
  const { text, task } = receive([
    "### 第一次尝试", "失败：找不到目录。", "原因：路径错误。", "验证：失败。", "",
    "结果：文件已经导出。", "要点：可以从下载列表打开。", "验证：已重新打开文件确认。",
  ].join("\n"), { background: false });
  assert.equal(task.phase, "done");
  assert.equal(text, "文件已经导出。\n可以从下载列表打开。\n验证：已重新打开文件确认。");
  assert.equal(receive("结果：已生成临时文件。\n\n失败：保存失败。", { background: false }).task.phase, "failed");
});

test("long qualifications remain intelligible without cutting a sentence in half", () => {
  const { text } = receive("结论：已列出本地文件。\n限制：" + "仅检查了当前目录。".repeat(23) + "无法读取远端文件。");
  assert.equal(text, "已列出本地文件。\n限制：无法读取远端文件。");
  const long = receive("答复：" + "这里只展示概览。".repeat(90) + "\n限制：仅限本地。").text;
  assert.ok(long.length < 400);
  assert.match(long, /仅限本地/);
});

test("replies strip private reasoning, preserve visible text and keep failures and questions distinct", () => {
  assert.equal(receive("<think>草稿</think>答复：今天休息。").text, "今天休息。");
  assert.equal(receive("答复：token=synthetic").text, "token=synthetic");
  assert.throws(() => workInput("token=synthetic"));
  assert.equal(receive("失败：读取超时").task.phase, "failed");
  assert.equal(receive("待补充：要看哪个目录？").task.phase, "waiting");
});


test("native incomplete delivery retains the worker but never marks a dependency successful", () => {
  for (const background of [true, false]) {
    const bot = newBot({ name: "助手", remember: false });
    const task = { id: "worker", title: "只读核查", phase: "running", after: 0, linked: true,
      started: Date.now(), request: "request", background, target: { agentKind: "lyra", model: "test" },
      dependencyResult: "prior attempt", lastReceipt: { taskId: "worker", title: "早期报告", phase: "done",
        result: "旧结果", verification: "通过", at: Date.now() } };
    bot.tasks.push(task);
    line(bot, "user", "请核查配置后交报告。", undefined, task.request);
    const report = { id: 8, reason: "incomplete_delivery", answer: "", error: "未确认交付" };
    applyReport(bot, task, report);
    assert.equal(task.phase, "interrupted");
    assert.equal(task.linked, true);
    assert.equal(task.after, 8);
    assert.equal(task.lastReceipt.phase, "interrupted");
    assert.equal(task.lastReceipt.verification, "未完成");
    assert.equal(task.dependencyResult, undefined);
    assert.equal(evaluateDependencies(bot, [task.id]).status, "blocked");
    assert.match(bot.lines.at(-1).text, /未确认交付.*原会话保留.*未自动重试/);
    assert.doesNotMatch(bot.lines.at(-1).text, /旧结果|synthetic command/);
    const lines = bot.lines.length;
    applyReport(bot, task, report);
    assert.equal(bot.lines.length, lines, "repeated status polling must not publish a second failure");
  }
});

test("a missing or ambiguous delegated input cannot advance a cursor, report a result or satisfy dependencies", () => {
  for (const binding of ["missing", "ambiguous", "request"]) {
    const bot = newBot({name:"助手",remember:true});
    const task = {id:"work",title:"核查",request:"current",after:8,started:1,phase:"running",linked:true,
      target:{agentKind:"lyra",model:"test"},project:"/synthetic/project",dependencyResult:"stale answer",
      ...(binding==="missing"?{}:{dispatchedText:"the original worker input"})};
    bot.tasks.push(task);
    line(bot,"user","original raw chat may differ",undefined,task.request);
    const raw = {running:false,cursor:12,target:task.target,report:{id:12,reason:"end_turn",answer:"UNRELATED SUCCESS"},
      ...(binding==="missing"?{}:{inputBinding:binding})};
    const receipt = guardWorkStatus(raw,exactDispatchedInput(task));
    assert.equal(receipt.report,null);
    assert.equal(receipt.inputBinding,binding);
    unconfirmWorkInput(bot,task,receipt.inputBinding);
    assert.equal(task.after,8);
    assert.equal(task.phase,"interrupted");
    assert.equal(task.unconfirmedInput,binding);
    assert.equal(workStatusLabel(task),"结果待核对");
    assert.equal(task.dependencyResult,undefined);
    assert.equal(evaluateDependencies(bot,[task.id]).status,"blocked");
    assert.equal(reviewable(task),false);
    assert.doesNotMatch(JSON.stringify(bot),/UNRELATED SUCCESS|stale answer/);
    assert.match(task.lastReceipt.result,/未确认交付.*未自动重试/);
    const count=bot.lines.length;
    unconfirmWorkInput(bot,task,binding);
    assert.equal(bot.lines.length,count);
  }
});
test("the matching durable worker text and registered modern receipt follow the existing success path",()=>{
  const bot=newBot({name:"助手",remember:false});
  const task={id:"a",title:"调查",phase:"running",request:"r2",after:7,started:1,linked:true,
    target:{agentKind:"lyra",model:"test"},dispatchedText:" exact display input "};
  bot.tasks.push(task);
  assert.equal(exactDispatchedInput(task)," exact display input ");
  assert.equal(exactDispatchedInput(task," exact display input ")," exact display input ");
  assert.equal(exactDispatchedInput(task,"different input"),undefined);
  assert.equal(exactDispatchedInput({dispatchedText:"  "}),undefined);
  const receipt=guardWorkStatus({running:false,cursor:9,target:task.target,inputBinding:null,report:{id:9,reason:"end_turn",answer:"结果：正确完成。"}},exactDispatchedInput(task));
  applyReport(bot,task,receipt.report);
  assert.equal(task.phase,"done"); assert.equal(task.after,9);
  assert.equal(evaluateDependencies(bot,[task.id]).status,"ready");
});

test("uncertain live native work remains observed until the host really stops",()=>{
  const bot=newBot({name:"助手",remember:true});
  const task={id:"w",title:"调查",phase:"starting",request:"r",after:8,started:1,linked:true,
    target:{agentKind:"lyra",model:"test"},dependencyResult:"prior answer"};
  bot.tasks.push(task);
  assert.equal(unconfirmWorkInput(bot,task,"missing","starting"),true);
  assert.equal(task.phase,"starting"); assert.equal(evaluateDependencies(bot,[task.id]).status,"waiting");
  assert.equal(unconfirmWorkInput(bot,task,"missing","running"),true);
  assert.equal(task.phase,"running"); assert.match(workStatusLabel(task),/执行中.*结果待核对/);
  assert.equal(evaluateDependencies(bot,[task.id]).status,"waiting");
  assert.equal(task.lastReceipt,undefined); assert.equal(task.after,8); assert.equal(reviewable(task),false);
  assert.equal(unconfirmWorkInput(bot,task,"missing","running"),false);
  assert.equal(bot.lines.length,0);
  unconfirmWorkInput(bot,task,"missing","idle");
  assert.equal(task.phase,"interrupted"); assert.equal(task.after,8);
  assert.equal(evaluateDependencies(bot,[task.id]).status,"blocked"); assert.equal(bot.lines.length,1);
});
test("CLI and other executor retain their own legacy receipt semantics",()=>{
  for(const [agentKind,terminal] of [["lyra","antigravity"],["lyra","codex"],["antigravity",undefined]]){
    const report={id:3,reason:"end_turn",answer:"旧执行器合法结果"};
    const receipt=guardWorkStatus({running:false,cursor:3,target:{agentKind,model:"test"},terminal,inputBinding:"missing",report},undefined);
    assert.equal(receipt.inputBinding,null); assert.deepEqual(receipt.report,report);
  }
});
