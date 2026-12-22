import assert from "node:assert/strict";
import test from "node:test";
import { buildRouting } from "../src/bots/routing.ts";
import { buildMattersDigest, focusContext } from "../src/bots/conversation.ts";
import { resolveHandoff } from "../src/bots/handoff.ts";

const task = (id, title, started) => ({
  id, title, started, linked: true, phase: "running", request: id, matter: { id: "m-" + id, title },
});
const login = task("a", "修登录按钮", 1);
const build = task("b", "排查构建失败", 2);
const bot = {
  tasks: [login, build],
  lines: [
    { id: "a", role: "user", text: "检查登录，先别合并", topicTask: "a" },
    { id: "late", role: "assistant", text: "另一个任务已完成", task: "b", workUpdate: "done" },
  ],
};
function resolve(input, packet, source = bot, ref) {
  const route = buildRouting(source, input);
  return resolveHandoff({ handoff: true, packet }, {
    ...source, lines: [...source.lines, { id: "now", role: "user", text: input }],
  }, "now", input, ref, route);
}
const fresh = { action: "start", title: "生成文档", prompt: "更新 README" };
const again = { action: "continue", matter_id: "m-a", step_title: "再次核实", delivery: "answer" };

test("an independent goal stays independent even when it names an earlier task or uses a conversational cue", () => {
  for (const text of ["顺便查下另一个项目的构建失败", "用 Codex 给 README 写目录", "参考修登录按钮的做法写份教程"]) {
    const work = resolve(text, fresh);
    assert.equal(work.action, "start", text);
    assert.equal(work.threadId, undefined);
  }
  for (const text of ["重新看", "再查一下", "继续", "用反重力cli做，再查一下"]) {
    assert.equal(resolve(text, fresh).threadId, login.id, text);
    assert.equal(resolve(text, again).threadId, login.id, text);
  }
});

test("ask for a missing or conflicting matter instead of guessing a running worker", () => {
  for (const [text, matter_id] of [["帮我复查一下", "missing"], ["重新看", "m-b"], ["在「修登录按钮」任务里继续测试", "m-b"]]) {
    const result = resolve(text, { ...again, matter_id });
    assert.equal(result.action, "chat", text);
    assert.ok(result.choices.some(c => c.id === login.id));
  }
  const selected = { kind: "task", id: build.id, title: build.title };
  assert.equal(resolve("继续", again, bot, selected).threadId, build.id);
  assert.equal(resolve("另开一个任务，写文档", again, bot, selected).action, "start");
  assert.equal(resolve("接着查", { action: "continue", prompt: "查一下" }, {tasks:[],lines:[]}).action, "chat");
});

test("questions and feedback stay conversational, a second concrete instruction still runs", () => {
  for (const text of ["为何没有创建任务", "为什么要测试？", "不对", "你说呢", "算了", "先别做", "只讨论，不要执行", "我没让你改代码"]) {
    assert.equal(resolve(text, again).action, "chat", text);
  }
  for (const text of ["为什么测试会失败？帮我跑一下看看", "只查日志，不要改代码"]) {
    const work = resolve(text, again);
    assert.equal(work.action, "continue", text);
    assert.equal(work.background, true);
  }
  assert.equal(resolve("不要改主界面，只改导出按钮", fresh).action, "start");
  assert.equal(resolve("只查日志，不要改代码", fresh).action, "chat");
  assert.equal(buildRouting(bot, "为何没有创建任务").target?.id, login.id);
});

test("a named progress question stays read only even if the model emits a handoff", () => {
  for (const text of ["排查构建失败好了吗？", "「排查构建失败」的进度呢", "任务「排查构建失败」怎么样了"]) {
    const route = buildRouting(bot, text);
    assert.equal(route.statusOnly, true, text);
    assert.equal(route.target?.id, build.id);
    assert.equal(resolve(text, fresh).action, "chat");
  }
  assert.equal(buildRouting(bot, "排查构建失败好了吗？完成后再跑一次").statusOnly, false);
  assert.equal(buildRouting(bot, "做到哪了").target?.id, login.id);
});

test("pin the selected matter and preserve only its human turns and public answer", () => {
  const focus = { ...login, background: true, phase: "done" };
  const crowded = {
    tasks: [focus, ...Array.from({length: 20}, (_, i) => task("other-" + i, login.title, i + 3))],
    lines: [...bot.lines,
      { id: "reply", role: "assistant", topicTask: "a", text: "查到两处问题。\n第二处在入口。" },
      { id: "progress", role: "assistant", topicTask: "a", chatModel: "", text: "已完成" },
      { id: "q", role: "user", topicTask: "a", text: "第二处呢" },
      { id: "preference", role: "user", topicTask: "a", preference: true, text: "个人偏好" },
      { id: "secret", role: "user", topicTask: "a", text: "password=private-value" },
      { id: "now", role: "user", topicTask: "a", text: "当前消息" },
    ],
  };
  const digest = buildMattersDigest(crowded, 12, {includeMatterIds:new Set(["m-a"])});
  assert.equal(digest.length, 12);
  assert.equal(digest[0].latestTaskId, "a");
  assert.deepEqual(focusContext(crowded, focus, "now"), {
    matterId: "m-a", taskId: "a", recentRequests: ["检查登录，先别合并", "第二处呢"],
    lastAnswer: "查到两处问题。\n第二处在入口。",
  });
});

test("a bare recheck cannot resurrect a topic after a conversation change or invent a goal", () => {
  const changed = { ...bot, lines: [...bot.lines, { id:"other", role:"user", text:"周末出去玩" }] };
  for (const text of ["重新看", "重做", "再验证一次"]) {
    assert.equal(resolve(text, again, changed).action, "chat");
    assert.equal(resolve(text, fresh, {tasks:[], lines:[]}).action, "chat");
  }
});

test("a mistaken matter ID cannot turn a refusal or a status inquiry into an executable choice", () => {
  for (const text of ["不要改代码", "别动", "先别做", "完成了吗", "不对"]) {
    const result = resolve(text, {...again, matter_id:"missing"});
    assert.equal(result.action, "chat", text);
    assert.equal(result.choices, undefined, text);
    assert.equal(resolve(text, again).action, "chat", text);
  }
  for (const text of ["比较这两个提交实际改了哪些文件", "为什么测试会失败？请在本机复现"]) {
    assert.equal(resolve(text, again).action, "continue", text);
  }
});
