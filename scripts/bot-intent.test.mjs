import assert from "node:assert/strict";
import test from "node:test";
import { buildRouting } from "../src/bots/routing.ts";
import { buildMattersDigest, focusContext } from "../src/bots/conversation.ts";
import { answerDiscussion, resolveHandoff } from "../src/bots/handoff.ts";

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

test("a repeated user goal survives a manual stop without merging other dates, projects or ambiguous lookalikes", () => {
  const work = {...task("g","统计今日提交代码量",Date.now()), phase:"cancelled",project:"/one"};
  const text = "查查看我今天一共提交了多少代码";
  const prior = {tasks:[work],lines:[{id:"g",role:"user",text,topicTask:"g"}]};
  const packet = {action:"start",title:"统计今日代码提交量",step_title:"核实提交量"};
  for (const input of [text,"再查一下","再统计一下今天的代码提交量","统计今日代码提交量"]) {
    const result = resolve(input,packet,prior);
    assert.equal(result.threadId,"g",input);
    assert.equal(result.matterId,"m-g");
  }
  for (const input of ["统计昨天的代码提交量","统计今日代码提交次数","另开任务统计今日代码提交量","统计仓库 A 今天的代码提交量"]) {
    assert.equal(resolve(input,packet,prior).action,"start",input);
  }
  assert.equal(resolve(text,{...packet,cwd:"/two"},prior).action,"start");
  assert.equal(resolve(text,packet,{...prior,tasks:[work,{...task("other",work.title,Date.now()),project:"/two"}]}).action,"start");
  assert.equal(resolve(text,packet,{...prior,tasks:[{...work,started:Date.now()-86400000}]}).action,"start");
});

test("a narrower scope targets the same active or interrupted job, but a change of subject drops it", () => {
  const text = "只看nova和vega就行了";
  for (const phase of ["running","interrupted"]) {
    const prior = {...bot,tasks:[{...login,phase},build]};
    assert.equal(resolve(text,fresh,prior).threadId,"a");
    assert.equal(resolve(text,again,prior).threadId,"a");
    assert.equal(resolve("只看另一个项目的登录记录",fresh,prior).action,"start");
    const changed = {...prior,lines:[...prior.lines,{id:"switch",role:"user",text:"刚才看了个电影"}]};
    assert.equal(resolve(text,fresh,changed).action,"start");
  }
  assert.equal(resolve(text,fresh,{...bot,tasks:[{...login,phase:"cancelled"}]}).action,"start");
});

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

test("a rejected handoff returns to the actual question before interpreting worker metadata", () => {
  const packet = { ...again, reply:"已开始修改。", wait_for:["missing"] };
  for (const input of ["为何点击打开工作会话，bot的滚动条也会改变", "请问为什么默认值又变了？",
    "切换标签就回到顶部，这是为什么？", "为什么不能复用会话？不要开新任务", "Why does it jump?"]) {
    for (const delivery of ["report","answer"]) {
      const result = resolve(input, {...packet,delivery});
      assert.equal(result.action,"chat",input);
      assert.equal(result.needsAnswer,true,input);
      assert.doesNotMatch(result.reply,/派发|前置任务|已开始修改|登录|构建/);
      assert.equal(result.choices,undefined);
    }
  }
  assert.equal(resolve("为什么会变？帮我修复它",fresh).action,"start");
  assert.equal(resolve("查一下切换后是什么原因",again).background,true);
});

test("answer retry is text-only, scoped to the question and fails closed", async () => {
  const input="为什么会这样？";
  const b={tasks:[{...login,lastReceipt:{phase:"done",result:"stale-result"}},build],lines:[
    ...bot.lines,{id:"secret",role:"user",text:"secret=do-not-send"},
    {id:"memory",role:"user",text:"私人偏好",preference:true},
    {id:"answer",role:"assistant",text:"私人回复",privateContext:true},
    {id:"now",role:"user",text:input},
  ]};
  const result=await answerDiscussion(b,"now",input,login.id,async raw=>{
    const context=JSON.parse(raw);
    assert.equal(context.input,input);
    assert.equal(context.focus.title,login.title);
    assert.doesNotMatch(raw,/私人|do-not-send|stale-result|构建|另一个任务/);
    return "可能是本地设置发生了变化。";
  });
  assert.equal(result,"可能是本地设置发生了变化。");
  for (const raw of ["", "这次没有派发工作。", "delegate_work", '{"action":"start"}', "token=example", null]) {
    assert.equal(await answerDiscussion(b,"now",input,undefined,async()=>raw),undefined);
  }
  assert.equal(await answerDiscussion(b,"now",input,undefined,async()=>{throw Error("offline");}),undefined);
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

test("a discussion can become a scoped investigation or implementation without a manual task selection", () => {
  const discussion = {
    tasks: [build],
    lines: [
      { id:"question", role:"user", text:"为什么导出后编码错乱？先不要发布" },
      { id:"proposal", role:"assistant", text:"建议统一使用 UTF-8 并补回归测试" },
      { id:"receipt", role:"assistant", task:"b", workUpdate:"done", text:"其他工作的结论" },
    ],
  };
  const investigation = resolve("你用子agent查查", {action:"start",title:"核实原因"}, discussion);
  assert.equal(investigation.action,"start");
  assert.equal(investigation.background,true);
  assert.match(investigation.brief,/导出后编码错乱.*先不要发布/);
  assert.doesNotMatch(investigation.brief,/其他工作的结论|建议统一/);
  const adoption = resolve("那就按方案做", {action:"start",title:"修复编码"}, discussion);
  assert.match(adoption.brief,/先不要发布/);
  assert.match(adoption.brief,/UTF-8/);
  assert.equal(resolve("你用子agent查查", fresh, bot).threadId, login.id);
  assert.equal(resolve("你用子agent查查", fresh, {tasks:[],lines:[]}).action, "chat");
  for (const input of ["再查查","再看看","重新试试"]) {
    assert.equal(resolve(input,{...again,matter_id:"m-b"},discussion).action,"chat");
  }
});

test("conditions keep the latest prerequisite even if the model omits wait_for or names the root", () => {
  const first = {...login,id:"m-a",phase:"done"};
  const history = {...bot,tasks:[first,login,build]};
  const input = "这个做完后，其余几个验证通过了也帮我合入";
  for (const packet of [fresh,{...fresh, wait_for:[first.id]}]) {
    const next = resolve(input,packet,history);
    assert.equal(next.action, "start");
    assert.deepEqual(next.waitFor, [login.id]);
  }
});

test("only explicit human stop commands can interrupt focused work, never a negative or a question", async () => {
  const { stopIntent } = await import("../src/bots/stopIntent.ts");
  const stop = (text,source=bot,ref)=>stopIntent(source,text,ref,buildRouting(source,text));
  for(const text of ["你先停止吧","算了先停一下","停止当前任务","请帮我取消这个工作","stop"]) {
    assert.equal(stop(text).task.id, login.id,text);
    assert.equal(resolve(text,again).action,"chat");
  }
  for(const text of ["别停止","不要停","先别改","为什么停止了？","修复停止任务的按钮"]) assert.equal(stop(text),undefined,text);
  assert.equal(resolve("别停止",again).action,"chat");
  assert.equal(stop("停止「排查构建失败」").task.id,build.id);
  const changed = {...bot,lines:[...bot.lines,{id:"new",role:"user",text:"换个话题"}]};
  assert.equal(stop("停一下",changed).choices.length,2);
  assert.equal(stop("停一下",changed,{kind:"task",id:build.id}).task.id,build.id);
  assert.equal(stop("停一下",{...bot,tasks:[{...login,phase:"done"},build]}).task,undefined);
  assert.equal(stop("取消等待").task,undefined);
});

test("stopping the selected step never redirects to a parallel sibling in the same matter", async () => {
  const {stopIntent} = await import("../src/bots/stopIntent.ts");
  const sibling = {...build, matter:login.matter};
  const text = "停止当前任务";
  for(const paged of [true,false]){
    const selected = {id:"request",role:"user",topicTask:login.id,text:"它的进度呢",replyTo:{kind:"task",id:login.id}};
    const source = {tasks:[login,sibling], lines:paged?[]:[selected], lastHumanTurn:{id:selected.id, task:login.id}};
    assert.equal(stopIntent(source,text,undefined,buildRouting(source,text)).task.id,login.id);
    source.tasks[0]={...login,phase:"done"};
    assert.equal(stopIntent(source,text,undefined,buildRouting(source,text)).task,undefined);
  }
});

test("cancelling a form declines only that choice, including typed options and archived questions", async () => {
  const { stopIntent } = await import("../src/bots/stopIntent.ts");
  const { clarificationReference } = await import("../src/bots/routing.ts");
  const ask = {id:"ask",role:"assistant",askSource:"a",topicTask:login.id,text:"是否发送构建报告？",
    askForm:{fields:[{options:[{label:"取消",value:"取消"}]}]}};
  const view={...bot,lines:[...bot.lines,ask]};
  const ref={...clarificationReference(view,"取消"),task:login.id};
  for(const source of [bot,view]){
    const stop = stopIntent(source,"取消",ref,buildRouting(source,"取消"),"now",source===bot?ask:undefined);
    assert.equal(stop.task,undefined);
    assert.match(stop.reply,/选择/);
  }
});
