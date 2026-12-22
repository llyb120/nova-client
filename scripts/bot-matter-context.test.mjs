import assert from "node:assert/strict";
import test from "node:test";
import { workInput } from "../src/bots/conversation.ts";
import { priorMatterContext } from "../src/bots/matterContext.ts";

const matter = { id: "m", title: "整理配置" };
const step = (id, extra = {}) => ({ id, request: id, title: "整理配置", matter, phase: "done", ...extra });
const user = (id, text, extra = {}) => ({ id, role: "user", text, ...extra });

function context(tasks, parent, lines, reads = []) {
  return priorMatterContext(tasks, parent, async id => {
    reads.push(id);
    return lines.find(l => l.id === id);
  });
}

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
