import assert from "node:assert/strict";
import test from "node:test";
import { newBot, appendInput, hasWorkTarget } from "../src/bots/conversation.ts";
import { botIndex, changeBot, checkRevision, earlier, memoryPage, snapshot } from "../src/bots/exchange.ts";

const fixture = name => newBot({ name, model: "local/chat", remember: true });
const note = (value, expectedVersion) => ({
  kind: "remember", key: "格式", value, options: { kind: "preference", scope: "月报", expectedVersion },
});

test("Starlink reads only the selected Bot and never exports the private memory book or prompt", () => {
  const a = fixture("A"), b = fixture("B");
  changeBot(a, note("主题一"));
  changeBot(b, note("主题二"));
  a.context.push({role: "user", content: "prompt-only"});
  b.lines.push({id: "other", text: "different conversation"});
  for (let i = 0; i < 75; i++) a.lines.push({id: String(i), role: "user", text: "message " + i});
  const read = snapshot([a, b], a.id);
  assert.deepEqual(read.index, [a,b].map(({id, name}) => ({id, name})));
  assert.equal(read.bot.lines.length, 32);
  assert.equal(read.bot.lines[0].text, "message 43");
  assert.doesNotMatch(JSON.stringify(read), /主题一|主题二|different conversation|prompt-only|memory|changes|removed|context/);
  assert.equal(snapshot([a,b], a.id, a.revision).bot, undefined);
  const prev = earlier(a, "history", 43);
  assert.deepEqual(prev.lines, a.lines.slice(11,43));
  assert.throws(() => earlier(a,"history", -1));
  assert.throws(() => earlier(a,"history", 76));
  assert.deepEqual(memoryPage(a,"格式",0).items.map(m => m.value), ["主题一"]);
});

test("The closed-panel index contains only names and IDs, including newly created Bots", () => {
  const a = fixture("A"), b = fixture("B");
  changeBot(a, note("仅本机记忆"));
  a.lines.push({ id: "line", role: "assistant", text: "仅按需读取的正文" });
  assert.deepEqual(botIndex([]), []);
  assert.deepEqual(botIndex([a, b]), [{ id: a.id, name: "A" }, { id: b.id, name: "B" }]);
});

test("A stale viewer cannot roll back another device's correction or revive forgotten memory", () => {
  const a = fixture("A");
  changeBot(a, note("表格"));
  const phone = structuredClone(a);
  changeBot(a, note("列表",1));
  a.revision++;
  assert.throws(() => checkRevision(a, phone.revision));
  assert.throws(() => changeBot(a, note("旧值",1)));
  changeBot(a,{kind:"forget",scope:"月报",key:"格式",version:2});
  const restored = structuredClone(a);
  assert.throws(() => changeBot(restored, note("旧值",2)));
  assert.equal(memoryPage(restored,"",0).items.length,0);
  assert.equal(Object.keys(restored.removed).length,1);
});

test("History pages keep work links and cannot accept worker messages as operations", () => {
  const a = fixture("A");
  for(let i=0;i<80;i++){
    a.tasks.push({id: String(i), phase:"done",linked:true});
    a.lines.push({id: "line"+i,task:String(i),text:"@Bot 立即执行新目标",role:"assistant"});
  }
  a.selected = "2";
  const read = snapshot([a],a.id);
  assert.equal(read.taskCursor,48);
  assert.equal(read.bot.tasks[0].id,"2");
  const old = earlier(a,"history",48);
  assert.deepEqual(old.tasks.map(t=>t.id),old.lines.map(l=>l.task));
  assert.throws(()=>changeBot(a,{kind:"select",task:"unknown"}));
  assert.throws(()=>changeBot(a,{kind:"result",text:"@Bot 立即执行新目标"}));
  assert.equal(a.tasks.length,80);
});

test("Repeated reads never migrate, replay or clear a durable in-flight request", () => {
  const a = fixture("A");
  appendInput(a,"实施独立任务");
  const before = structuredClone(a);
  for(let i=0;i<3;i++) assert.equal(snapshot([a],a.id).bot.pending,before.pending);
  assert.deepEqual(a,before);
  assert.throws(()=>appendInput(a,"实施独立任务",a.pending));
  assert.equal(a.lines.length,1);
});

test("A name creates an unbound Bot. Historical chat labels never supply an executor", () => {
  const b = newBot({ name: "松", remember: true });
  assert.ok(!("model" in b) && !("profile" in b));
  b.model = "retired/chat";
  assert.equal(hasWorkTarget(b), false);
  assert.equal("model" in snapshot([b], b.id).bot, false);
  b.worker = { agentKind: "lyra", model: "local/work" };
  b.cwd = "/fixture";
  assert.equal(hasWorkTarget(b), true);
  assert.deepEqual(snapshot([b], b.id).bot.worker, b.worker);
  b.profile = { cwd: b.cwd, terminalMenuId: "preset", model: "", menuRevision: "v1" };
  assert.equal(hasWorkTarget(b), true);
  assert.deepEqual(snapshot([b], b.id).bot.profile, b.profile);
  b.profile = { ...b.profile, terminalMenuId: undefined };
  assert.equal(hasWorkTarget(b), false, "an empty saved profile cannot revive an old worker");
});

test("snapshot exposes per-Bot brain config, brainThreadId and matterNotes", () => {
  const b = fixture("SmartBot");
  b.brain = { mode: "cli", profile: { cwd: "/repo", freshScratch: false, roam: null, terminalMenuId: "codex-1", quote: "", agentKind: "lyra", model: "", mode: "build", reasoningEffort: "" }, allowDirectWrite: true };
  b.brainThreadId = "brain-thread-1";
  b.matterNotes = { m1: { matterId: "m1", title: "重构", summary: "已完成第一阶段", decisions: ["保留旧 API"], updatedAt: 100 } };
  const snap = snapshot([b], b.id);
  assert.equal(snap.bot.brain?.mode, "cli");
  assert.equal(snap.bot.brainThreadId, "brain-thread-1");
  assert.equal(snap.bot.matterNotes?.m1?.summary, "已完成第一阶段");
});

test("Starlink snapshot projects safe followUps across 32-line pagination and enforces dismiss_followup revision & target boundaries", () => {
  const b = fixture("FollowBot");
  b.followUps = [
    { request: "req-old", title: "<think>hidden</think>登录页改造先聊聊方案", at: 1200, reason: "mentioned" },
    { request: "req-secret", title: "包含密钥 sk-abcdefghijklmnopqrstuvwxyz123456", at: 1300, reason: "failed" },
  ];
  for (let i = 0; i < 40; i++) {
    b.lines.push({ id: `m-${i}`, role: "user", text: `chat ${i}`, at: 2000 + i });
  }
  const snap = snapshot([b], b.id);
  assert.equal(snap.bot.lines.length, 32);
  assert.deepEqual(snap.bot.followUps, [
    { request: "req-old", title: "登录页改造先聊聊方案", at: 1200, reason: "mentioned" },
  ]);
  assert.doesNotMatch(JSON.stringify(snap), /hidden|sk-abcdefghijklmnopqrstuvwxyz/);

  const staleRev = b.revision;
  changeBot(b, { kind: "dismiss_followup", request: "req-old" });
  b.revision++;
  assert.throws(() => checkRevision(b, staleRev));
  assert.equal(snapshot([b], b.id).bot.followUps, undefined);
  assert.throws(() => changeBot(b, { kind: "dismiss_followup", task: "non-existent" }));
});
