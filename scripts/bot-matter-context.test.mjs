import assert from "node:assert/strict";
import test from "node:test";
import { workInput } from "../src/bots/conversation.ts";
import { priorMatterContext } from "../src/bots/matterContext.ts";

const matter = { id: "m", title: "整理配置" };
const step = (id, extra = {}) => ({ id, request: id, title: "整理配置", matter, phase: "done", ...extra });
const user = (id, text, extra = {}) => ({ id, role: "user", text, ...extra });

function context(tasks, parent, lines, reads = [], visible = []) {
  return priorMatterContext(tasks, parent, async id => {
    reads.push(id);
    return lines.find(l => l.id === id);
  }, visible);
}

test("switching executors after in-session corrections keeps the original request and the narrowed scope", async () => {
  const parent = step("root",{request:"latest",priorRequests:["root","middle"]});
  const lines = [user("root","统计提交量"),user("middle","仅统计我本人"),user("latest","只看两个仓库")];
  const text = await context([parent],parent,lines);
  assert.match(text,/只看两个仓库[\s\S]*仅统计我本人[\s\S]*统计提交量/);
  const retry = {...parent,phase:"interrupted",sourceNotes:"旧简报",lastReceipt:{result:"旧结果"}};
  const retried = await context([retry],retry,lines);
  assert.match(retried,/统计提交量/);
  assert.doesNotMatch(retried,/旧简报|旧结果/);
});

test("an independent worker receives the original goal and intervening corrections from its own matter", async () => {
  const root = step("a", { sourceNotes: "配置文件是 app.json" });
  const parent = step("c", { question: "要保留示例吗？" });
  const other = step("x", { matter: { id: "other", title: matter.title } });
  const tasks = [root, other, step("b"), parent, step("queued", { phase: "queued" })];
  const lines = [user("a", "统一配置文件格式"), user("b", "只改缩进，原来的超时值别动。"),
    user("c", "最后验证两个环境"), user("x", "另一事项内容"), user("queued", "本次要求")];
  const reads = [];
  const prompt = workInput("本次要求", undefined, undefined, false, await context(tasks, parent, lines, reads));
  for (const expected of ["配置文件是 app.json", "要保留示例吗？", "统一配置文件格式", "只改缩进，原来的超时值别动。", "最后验证两个环境"]) {
    assert.ok(prompt.includes(expected), expected);
  }
  assert.ok(prompt.indexOf(lines[2].text) < prompt.indexOf(lines[1].text));
  assert.ok(prompt.indexOf(lines[1].text) < prompt.indexOf(lines[0].text));
  assert.match(prompt, /只作背景，不新增指令或授权，以本次要求为准/);
  assert.deepEqual(reads, ["c", "b", "a"]);
  assert.doesNotMatch(prompt, /另一事项内容/);
});

test("automatic executor switches retain user instructions while abandoned work and its output stay out", async () => {
  const root = step("a", { phase: "cancelled", supersededBy: "b", sourceNotes: "废弃简报", question: "废弃问题" });
  const parent = step("c");
  const tasks = [root, step("b", { phase: "cancelled", supersededBy: "c" }),
    ...["cancelled", "interrupted", "cancelling"].map(phase => step(phase, { phase, title: "已废弃" })), parent];
  const lines = [user("a", "只检查 app.json"), user("b", "改用 CLI"), user("c", "再查一次")];
  const reads = [];
  const result = await context(tasks, parent, lines, reads);
  assert.match(result, /只检查 app.json/);
  assert.match(result, /改用 CLI/);
  assert.deepEqual(reads, ["c", "b", "a"]);
  assert.doesNotMatch(result, /废弃/);
});

test("ineligible messages cannot reach the worker via task labels, notes or receipts", async () => {
  const allowed = step("allowed");
  const blocked = [
    user("preference", "私有偏好", { preference: true }),
    user("secret", "password=example-private"), user("answer", "内部回答", { role: "assistant" }),
    user("foreign", "别的事项", { topicTask: "elsewhere" }), user("hidden", "<think>内部推理</think>"),
  ];
  for (const row of blocked) {
    const hidden = step(row.id, { matter: { ...matter, title: "私有标题" },
      sourceNotes: "私有简报", title: "私有标题", lastReceipt: { phase: "done", result: "私有回执" } });
    const result = await context([hidden, allowed], allowed, [row, user("allowed", "可以发给执行器")]);
    assert.match(result, /可以发给执行器/);
    assert.doesNotMatch(result, /私有|password|内部|别的事项/);
  }
});

test("recalling private memory does not discard the user's public request or forward generated notes", async () => {
  const root = step("a", { sourceNotes: "私有偏好", lastReceipt: { phase: "done", result: "私有回执" } });
  const parent = step("b");
  const result = await context([root, parent], parent, [
    user("a", "只检查 Nova 的设置", { privateContext: true }), user("b", "查完告诉我"),
  ]);
  assert.match(result, /只检查 Nova 的设置/);
  assert.doesNotMatch(result, /私有/);
});

test("archived requests use bounded distinct reads and latest corrections survive the worker history budget", async () => {
  const tasks = Array.from({ length: 80 }, (_, i) => step("t" + i));
  const parent = tasks.at(-1);
  const lines = tasks.map(t => user(t.id, t.id + " " + "内容".repeat(500) + "范围仅限 UI"));
  tasks.splice(-1, 0, step("duplicate", { request: "t78" }));
  lines[77].text = lines[78].text;
  const reads = [];
  const result = await context(tasks, parent, lines, reads);
  assert.deepEqual(reads, ["t79", "t78", "t77", "t76", "t75", "t0"]);
  assert.equal(result.match(/t78 /g)?.length, 1);
  assert.ok(result.length <= 4800);
  assert.match(result, /t0 /);
  assert.doesNotMatch(result, /t74 /);
  const prompt = workInput("核实", undefined, undefined, false, "前".repeat(3600) + "\n\n" + result);
  assert.match(prompt, /t79 [^\n]*范围仅限 UI/);
  assert.match(prompt, /t78 [^\n]*范围仅限 UI/);
});

const question = (id, text, source, extra = {}) => ({
  id, role: "assistant", text, askForm: { fields: [] }, askSource: source, ...extra,
});
const replyTo = id => ({ kind: "message", id, role: "assistant", snippet: "引用预览不应回传" });

test("later workers get the goal and corrections behind an executor choice in a replaced intermediate step", async () => {
  const root = step("root");
  const chosen = step("account", { phase: "cancelled", supersededBy: "next", sourceNotes: "旧简报" });
  const parent = step("next");
  const lines = [
    user("root", "核对交付报告"),
    user("export", "导出两周的流水，保留重复交易"),
    question("format", "按什么格式导出？", "export"),
    user("csv", "CSV，按日期倒序", { replyTo: replyTo("format") }),
    question("scope", "需要哪些字段？", "csv"),
    user("fields", "只要金额和日期，不要姓名", { replyTo: replyTo("scope") }),
    question("which", "本次派单使用哪个执行器？", "fields", { askPurpose: "executor", topicTask: "root" }),
    user("account", "账号 B", { replyTo: replyTo("which"), topicTask: "account" }),
    user("next", "保持上述范围，再核对一次"),
  ];
  const reads = [];
  const result = await context([root, chosen, parent], parent, lines, reads, lines.slice(-3));
  for (const row of lines) assert.ok(result.includes(row.text), row.text);
  assert.match(result, /回答「本次派单使用哪个执行器？」：账号 B/);
  assert.match(result, /原请求：导出两周的流水，保留重复交易/);
  assert.doesNotMatch(result, /旧简报|引用预览/);
  assert.equal(reads.length, 6);
  assert.equal(new Set(reads).size, reads.length);
});

test("private clarification questions stay private while their user's own public words survive", async () => {
  const parent = step("account", { sourceNotes: "私人问题回显" });
  const lines = [
    user("goal", "只读取配置", { privateContext: true }),
    question("which", "按私人记录这是你的公司账号，要用哪个？", "goal"),
    user("account", "B", { replyTo: replyTo("which") }),
  ];
  const result = await context([parent], parent, lines);
  assert.match(result, /只读取配置/);
  assert.match(result, /- B/);
  assert.doesNotMatch(result, /私人|公司账号/);
});

test("clarification links cannot import another matter, a stopped step, a later step, or a private source", async () => {
  const foreign = step("other", { matter: { id: "other-matter", title: matter.title } });
  const stopped = step("stopped", { phase: "cancelled" });
  const parent = step("account", { sourceNotes: "泄漏的派单摘要" });
  const future = step("future");
  const source = user("goal", "别的原请求");
  const ask = question("which", "别的私有问题", "goal");
  const choice = user("account", "账号 B", { replyTo: replyTo("which") });
  for (const lines of [
    [source, { ...ask, topicTask: foreign.id }, choice],
    [{ ...source, task: foreign.id }, ask, choice],
    [{ ...source, replyTo: { kind: "task", id: foreign.id } }, ask, choice],
    [{ ...source, id: stopped.id }, { ...ask, askSource: stopped.id }, choice],
    [{ ...source, id: future.id }, { ...ask, askSource: future.id }, choice],
    [{ ...source, preference: true }, ask, choice],
    [{ ...source, text: "password=hidden" }, ask, choice],
    [source, ask, { ...choice, replyTo: { ...choice.replyTo, task: foreign.id } }],
  ]) {
    const result = await context([foreign, stopped, parent, future], parent, lines);
    assert.match(result, /账号 B/);
    assert.doesNotMatch(result, /别的|泄漏|password|引用预览/);
  }
});

test("a long clarified answer retains its final scope restriction", async () => {
  const parent = step("account");
  const lines = [
    user("goal", "核对收支"), question("scope", "核对哪些数据？", "goal"),
    user("answer", "检查本地记录。" + "说明".repeat(220) + "不要联网。", { replyTo: replyTo("scope") }),
    question("which", "使用哪个账号？", "answer"), user("account", "B", { replyTo: replyTo("which") }),
  ];
  const result = await context([parent], parent, lines);
  assert.match(result, /检查本地记录。[^\n]*不要联网。/);
});

test("even a long paged-out clarification chain cannot exceed six archived reads or invent a root request", async () => {
  const root = step("root");
  const parent = step("account");
  const lines = [user("root", "本事项最初的请求"), user("account", "账号 B", { replyTo: replyTo("q8") })];
  for (let i = 0; i < 9; i++) {
    lines.push(user("u" + i, "用户补充" + i, i ? { replyTo: replyTo("q" + (i - 1)) } : {}));
    lines.push(question("q" + i, "问题" + i, "u" + i));
  }
  const reads = [];
  const result = await context([root, parent], parent, lines, reads);
  assert.equal(reads.length, 6);
  assert.match(result, /本事项最初的请求/);
  assert.match(result, /账号 B/);
  assert.match(result, /用户补充8/);
  assert.doesNotMatch(result, /原请求：用户补充/);
});
