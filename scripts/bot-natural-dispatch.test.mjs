import assert from "node:assert/strict";
import test from "node:test";
import { resolveHandoff } from "../src/bots/handoff.ts";
import { buildRouting } from "../src/bots/routing.ts";
import { decide, workInput } from "../src/bots/conversation.ts";

const request="now";
const own=(id,title)=>({id,title,linked:true,phase:"done"});
const line=(role,text,extra={})=>({id:Math.random().toString(),role,text,...extra});
const run=(input,lines=[],packet={action:"start"},tasks=[],ref,files=false)=>{
  const b={tasks,lines};
  return resolveHandoff({handoff:true,packet},{...b,lines:[...lines,line("user",input,{id:request})]},request,input,ref,buildRouting(b,input),files);
};
const input="能把这两个配置文件改一下吗？";
const fileA="app.json",fileB="test.toml",constraint="保留原来的超时",accept="现有测试通过";
const prior=[line("user",`要看的文件是 ${fileA} 和 ${fileB}。${constraint}；${accept}。`),line("assistant","已了解。")];
const packet={action:"start",context:[fileA,fileB,constraint],acceptance:[accept]};

test("a polite ask makes an actual, grounded ordinary work prompt without asking for wording",()=>{
  const d=run(input,prior,packet);
  assert.equal(d.action,"start"); const text=workInput(input,d.brief,d.acceptance);
  for(const x of [input,fileA,fileB,constraint,accept]) assert.ok(text.includes(x), x);
  assert.equal(decide(JSON.stringify({action:"start",title:"整理界面"}),"Would you mind tidying the dashboard?").action,"start");
  assert.equal(run("这两个配置文件有必要改吗？",prior,packet).action,"chat");
  assert.equal(run("先别改，只想讨论",prior,packet).action,"chat");
  assert.equal(run("你好",prior,packet).action,"chat");
});
test("unknown refs, unmatched context and attempts to use other tasks, private data or injected cwd fail closed",()=>{
  assert.equal(run(input,[],{action:"start"}).action,"chat");
  assert.equal(run("做",[],{action:"start"}).action,"chat");
  assert.equal(run("做",prior,packet).action,"start");
  const negative=run("现在做", [line("user","只改配置，不要发布")],{action:"start",context:["发布"]});
  assert.equal(negative.brief,"只改配置，不要发布");
  assert.equal(run(input,[],{action:"start"},[],undefined,true).action,"start");
  assert.equal(run(input,prior,{...packet,cwd:"/unrelated"}).action,"chat");
  assert.equal(run(input,prior,{...packet,context:["new invented file"]}).action,"chat");
  const contaminated=[line("user","old-private.conf",{topicTask:"old"}),line("assistant","raw tool result",{task:"old",workUpdate:"done"}),...prior];
  for(const quote of ["old-private.conf","raw tool result"]) assert.equal(run(input,contaminated,{...packet,context:[quote]}).action,"chat");
  assert.equal(run(input,[line("user","private setting",{preference:true}),...prior],{...packet,context:["private setting"]}).action,"chat");
  const same=run(input,contaminated,packet); assert.equal(same.action,"start");assert.doesNotMatch(same.brief,/old-private|raw tool/);
});
test("continuation follows human topic, not model-supplied IDs, latest receipt, or selection",()=>{
  const tasks=[own("a","配置清理"),own("b","其他任务")];
  const topic=[line("user","配置清理进度？",{topicTask:"a"}),line("assistant","另一项任务完成",{task:"b",workUpdate:"done"})];
  const d=run("能顺手统一下命名吗？",topic,{action:"continue",threadId:"b"},tasks);
  assert.equal(d.threadId,"a");
  assert.equal(run("接着改一下",[],{action:"continue"},tasks).action,"chat");
  assert.equal(run("在「无此会话」会话里继续测试",[],{action:"continue"},tasks).action,"chat");

  // Explicit task reference must not fail closed when the model quotes the referenced task title
  // or paraphrases context, while still rejecting private/other-task data.
  const lyraTasks = [own("t-vega", "Bot · 你查下vega的项目"), own("t-lyra", "Bot · 看看lyra怎么实现的")];
  const lyraRef = { kind: "task", id: "t-lyra", title: "Bot · 看看lyra怎么实现的", phase: "done" };
  const continued = run("lyra", [], { action: "continue", context: ["看看lyra怎么实现的", "重新查看实现细节"] }, lyraTasks, lyraRef);
  assert.equal(continued.action, "continue");
  assert.equal(continued.threadId, "t-lyra");
  // Follow-up via human topic (without explicit reply ref, e.g. "继续" or "再查下") also tolerates benign model paraphrases!
  const followViaTopic = run(
    "继续",
    [line("user", "lyra", { replyTo: lyraRef, topicTask: "t-lyra" })],
    { action: "continue", context: ["继续排查 lyra 实现细节"] },
    lyraTasks,
  );
  assert.equal(followViaTopic.action, "continue");
  assert.equal(followViaTopic.threadId, "t-lyra");
  const recheckViaTopic = run(
    "再查下",
    [line("user", "看看lyra怎么实现的", { topicTask: "t-lyra" })],
    { action: "continue", context: ["重新查看 lyra 源码"] },
    lyraTasks,
  );
  assert.equal(recheckViaTopic.action, "continue");
  assert.equal(recheckViaTopic.threadId, "t-lyra");
  const leakedOnContinue = run(
    "lyra",
    [line("user", "secret-project-note", { preference: true })],
    { action: "continue", context: ["secret-project-note"] },
    lyraTasks,
    lyraRef,
  );
  assert.equal(leakedOnContinue.action, "chat");
});

test("prose, examples, data and malformed handoff events are not executable",async()=>{
  const {brainDecision,finalBrainText}=await import("../src/bots/conversation.ts");
  const data=JSON.stringify({action:"start",title:"example"});
  const fence="```nova-action\n"+data+"\n```";
  for(const cli of [false,true]){
    for(const raw of [data, fence+"\nExample only", fence+"\n"+fence, fence.slice(0,-2)]){
      assert.equal(brainDecision(raw,cli).action,"chat");
    }
  }
  assert.equal(brainDecision(fence,false).action,"chat");
  assert.equal(brainDecision(fence,true).packet.action,"start");
  assert.equal(run("帮我生成文档",[],{}).action,"chat");
  assert.equal(finalBrainText([
    {type:"assistant",text:"Checking…"}, {type:"tool"},
    {type:"assistant",text:"First attempt"}, {type:"tool"},
    {type:"assistant",text:"The answer"}, {type:"assistant",text:"The answer"},
    {type:"assistant",text:"Details"},
  ]),"The answer\n\nDetails");
});

test("an unrelated human turn breaks old focus, even with a single historic task",()=>{
  const tasks=[own("a","Old project")];
  const lines=[line("user","Old project",{topicTask:"a"}),line("user","What is a semaphore?")];
  assert.equal(run("继续",lines,{action:"continue"},tasks).action,"chat");
  const waiting=[{...tasks[0],phase:"waiting",question:"CSV 或 XLSX？"}];
  assert.equal(run("XLSX",lines.slice(0,1),{action:"start"},waiting).threadId,"a");
  assert.equal(run("写一份新的会议纪要",lines.slice(0,1),{action:"start"},waiting).action,"start");
});

test("only the selected work's current result is included, without session IDs or unrelated notes",async()=>{
  const {appendInput,applyReport,newBot}=await import("../src/bots/conversation.ts");
  const b=newBot({name:"Fixture",remember:false});
  for(const id of ["A","B"]){
    const task={...own("thread-"+id,"task "+id),target:{model:"test"},after:0};
    b.tasks.push(task);
    applyReport(b,task,{id:1,reason:"end_turn",answer:"结果：result-"+id});
  }
  const packet=(focus)=>{
    appendInput(b,"question",undefined,{focus});
    return b.context.at(-1).content;
  };
  const scoped=packet(b.tasks[0]);
  assert.match(scoped,/result-A/);
  assert.doesNotMatch(scoped,/result-B|thread-|matterNotes/);
  assert.doesNotMatch(packet(undefined),/result-|thread-|matterNotes/);
  b.tasks[0].phase="running";
  assert.doesNotMatch(packet(b.tasks[0]),/result-|thread-|matterNotes/);
  applyReport(b,b.tasks[0],{id:2,reason:"end_turn",answer:"待补充：PDF or HTML?"});
  assert.match(packet(b.tasks[0]),/PDF or HTML/);
});

test("a mistaken new-session proposal can be narrowed to the current task or a direct answer",async()=>{
  const {checkNewGoal}=await import("../src/bots/handoff.ts");
  const input="The captions need to explain the comparison.";
  const current=own("first","Compare quarterly reports");
  const b={tasks:[current,own("other","other-project")],lines:[
    line("user","private preference",{preference:true}),
    line("user","Compare quarterly reports",{topicTask:current.id}),
    line("assistant","other-project finished",{workUpdate:"done",task:"other"}),
    line("user",input,{id:request}),
  ]};
  const proposed={action:"start",title:input,cwd:"/unused",brief:"not transferable"};
  const route=buildRouting({...b,lines:b.lines.slice(0,-1)}, input);
  const check=(verdict,d=proposed)=>checkNewGoal(d,b,request,input,route,async data=>{
    assert.doesNotMatch(data,/private preference|other-project|not transferable|unused/);
    return JSON.stringify(verdict);
  });
  assert.deepEqual(await check({intent:"same",threadId:"other"}),{action:"continue",title:current.title,threadId:current.id});
  assert.equal((await check({intent:"reply",reply:"Here is an explanation."})).reply,"Here is an explanation.");
  assert.equal((await check({intent:"unknown"})).action,"chat");
  assert.equal(await check({intent:"new"}),proposed);
  const chat={action:"chat",title:"",reply:"hello"};
  assert.equal(await check({intent:"new"},chat),chat);
});

test("an offered choice expires on a new human turn and cannot be used for a different candidate",async()=>{
  const {pendingRouteChoice}=await import("../src/bots/routing.ts");
  const target={kind:"task",id:"A",title:"Résumé"};
  const request=line("user","Apply the revised typography");
  const offer=line("assistant","Which one?",{routeChoices:{request:request.id,candidates:[target],hasAttachments:true}});
  const answer=line("user","Résumé");
  const lines=[request,offer,line("assistant","background receipt",{workUpdate:"done"}),answer];
  assert.deepEqual(pendingRouteChoice({lines},answer.id,target),{text:request.text,needsFiles:true});
  assert.equal(pendingRouteChoice({lines},answer.id,{...target,id:"B"}),undefined);
  assert.equal(pendingRouteChoice({lines},answer.id,{...target,kind:"session"}),undefined);
  lines.splice(2,0,line("user","Never mind"));
  assert.equal(pendingRouteChoice({lines},answer.id,target),undefined);
});

test("Dot-style delegate_work groups same-requirement follow-ups by matter_id and preserves clean titles & replies", async () => {
  const { buildMattersDigest } = await import("../src/bots/conversation.ts");
  const m1a = {
    ...own("step-1", "排查 Vega 规划、验证与中断"),
    stepTitle: "定位 Vega 预审与重复复核",
    matter: { id: "matter-vega", title: "排查 Vega 规划、验证与中断" },
    started: 1000,
    completedAt: 1200,
    lastReceipt: { taskId: "step-1", title: "定位 Vega 预审与重复复核", phase: "done", result: "15 次预审未留回执", verification: "已查日志", at: 1200 },
  };
  const m2 = {
    ...own("step-acp", "细化 Nova ACP 的不压缩规则"),
    matter: { id: "matter-acp", title: "细化 Nova ACP 的不压缩规则" },
    started: 2000,
    phase: "running",
  };
  const tasks = [m1a, m2];
  const digest = buildMattersDigest({ tasks });
  assert.equal(digest.length, 2);
  assert.equal(digest[0].matterId, "matter-acp");
  assert.equal(digest[0].status, "进行中");
  assert.equal(digest[1].matterId, "matter-vega");
  assert.equal(digest[1].latestStep, "定位 Vega 预审与重复复核");

  // Even when the user recently discussed matter-acp, an explicit matter_id from the model
  // cleanly collects a Vega follow-up into matter-vega without creating duplicate matters!
  const grouped = run(
    "现在卡死在这里了，看下复核为什么没显示原稿",
    [line("user", "细化 Nova ACP 的不压缩规则", { topicTask: "step-acp" })],
    {
      action: "continue",
      matter_id: "matter-vega",
      step_title: "排查复核失败不显示原稿",
      prompt: "查明复核失败时为何正文隐藏，并区分已核实成果与未验收草稿",
      reply: "可以，我来查为什么原稿没显示，并把已核实成果和草稿分开保留。",
      executor_hint: "Codex",
    },
    tasks,
  );
  assert.equal(grouped.action, "continue");
  assert.equal(grouped.matterId, "matter-vega");
  assert.equal(grouped.threadId, "step-1");
  assert.equal(grouped.stepTitle, "排查复核失败不显示原稿");
  assert.equal(grouped.reply, "可以，我来查为什么原稿没显示，并把已核实成果和草稿分开保留。");
  assert.equal(grouped.executorHint, "Codex");

  // Explicit "另开新任务" overrides matter_id and starts a brand-new matter with clean synthesized title.
  const fresh = run(
    "另开一个新任务，把长输出动画追赶优化一下",
    [],
    {
      action: "continue",
      matter_id: "matter-vega",
      title: "优化 Nova 长输出动画追赶",
      step_title: "排查滚动掉帧与追赶策略",
      reply: "好，我另开一个新事项专门优化长输出动画追赶。",
    },
    tasks,
  );
  assert.equal(fresh.action, "start");
  assert.equal(fresh.title, "优化 Nova 长输出动画追赶");
  assert.equal(fresh.stepTitle, "排查滚动掉帧与追赶策略");

  // Regression: concrete request referencing projects known from history/workspace (e.g. nova + vega MCP)
  // must NEVER be rejected with "我没能确定你指的是哪一项" when the model includes history-grounded cwd or context!
  const mcpCheck = resolveHandoff(
    {
      handoff: true,
      packet: {
        action: "start",
        title: "排查 Nova 看不到 Vega MCP 工具",
        step_title: "检查 Vega MCP 工具暴露与 Nova 发现逻辑",
        prompt: "对比 D:\\code\\vega 暴露的 MCP 工具与 D:\\code\\nova-client-master 发现到的工具列表，找出另外 5 个工具看不到的原因",
        reply: "好，我新开会话查一下 Nova 为什么看不到 Vega MCP 的另外 5 个工具。",
        context: ["D:\\code\\nova-client-master", "Vega MCP 工具暴露"],
        cwd: "D:\\code\\nova-client-master",
        delivery: "answer",
      },
    },
    { tasks, lines: [line("user", "查查nova为何看不到vega的mcp的另外5个工具", { id: request })] },
    request,
    "查查nova为何看不到vega的mcp的另外5个工具",
    undefined,
    buildRouting({ tasks, lines: [] }, "查查nova为何看不到vega的mcp的另外5个工具"),
    false,
    { knownCwds: ["D:\\code\\nova-client-master", "D:\\code\\vega"] },
  );
  assert.equal(mcpCheck.action, "start");
  assert.equal(mcpCheck.cwd, "D:\\code\\nova-client-master");
  assert.equal(mcpCheck.title, "排查 Nova 看不到 Vega MCP 工具");
  assert.equal(mcpCheck.background, true);

  // Also allow cwd grounded via JSON-escaped query_history / read_session output even if not in knownCwds.
  const historyCwdCheck = resolveHandoff(
    {
      handoff: true,
      packet: {
        action: "start",
        title: "排查 Vega MCP 工具暴露",
        prompt: "检查 D:\\code\\vega 的 MCP 工具注册清单",
        cwd: "D:\\code\\vega",
        delivery: "answer",
      },
    },
    { tasks, lines: [line("user", "查查nova为何看不到vega的mcp的另外5个工具", { id: request })] },
    request,
    "查查nova为何看不到vega的mcp的另外5个工具",
    undefined,
    buildRouting({ tasks, lines: [] }, "查查nova为何看不到vega的mcp的另外5个工具"),
    false,
    { historyTexts: [JSON.stringify({ matches: [{ id: "h1", title: "Vega MCP 调试", cwd: "D:\\code\\vega" }] })] },
  );
  assert.equal(historyCwdCheck.action, "start");
  assert.equal(historyCwdCheck.cwd, "D:\\code\\vega");
});

test("stopped/cancelled matters are excluded from active digest, implicit focus, and forced continue chains", async () => {
  const { buildMattersDigest, finish, newBot } = await import("../src/bots/conversation.ts");
  const bot = newBot({ name: "法克滤", remember: true });
  const wrongTask = {
    ...own("t-wrong", "Nova 事项：关联任务进度 + Dot 式布局"),
    request: "t-wrong",
    started: 1000,
    phase: "running",
    after: 0,
    matter: { id: "t-wrong", title: "Nova 事项：关联任务进度 + Dot 式布局" },
    target: { agentKind: "lyra", model: "gemini-4-neon-xhigh" },
  };
  bot.tasks.push(wrongTask);
  bot.selected = wrongTask.id;
  bot.lines.push(line("user", "你说呢", { id: "t-wrong", topicTask: "t-wrong" }));

  // User manually stops the wrong task
  finish(bot, wrongTask, "cancelled", "已停止。验证未完成。");
  assert.equal(wrongTask.phase, "cancelled");
  assert.equal(bot.selected, undefined, "stopping the selected task must clear sticky bot.selected");
  assert.equal(bot.stoppedNotices?.length, 1);
  assert.equal(bot.stoppedNotices?.[0]?.matterId, "t-wrong");

  // Default digest excludes cancelled/interrupted matters so the brain won't keep listing them
  assert.deepEqual(buildMattersDigest(bot), []);
  // Explicitly requesting stopped or naming that matterId still includes it when needed
  assert.equal(buildMattersDigest(bot, 12, { includeStopped: true }).length, 1);
  assert.equal(buildMattersDigest(bot, 12, { includeMatterIds: new Set(["t-wrong"]) }).length, 1);

  // User moves on to report a different bug: routing must drop the cancelled task from implicit focus & choices
  const nextInput = "手动取消任务后 bot的事项没有更新";
  const nextRoute = buildRouting(bot, nextInput);
  assert.equal(nextRoute.previous, undefined);
  assert.equal(nextRoute.target, undefined);
  assert.deepEqual(nextRoute.choices, []);
  assert.equal(nextRoute.uniqueWork, undefined);

  // Even if a stubborn LLM still tries to continue the stopped matter_id, resolveHandoff blocks chaining
  // and cleanly starts a new independent matter with the new step_title (never reusing the stopped title).
  const redirected = resolveHandoff(
    {
      handoff: true,
      packet: {
        action: "continue",
        matter_id: "t-wrong",
        title: "Nova 事项：关联任务进度 + Dot 式布局",
        step_title: "修复取消任务后事项状态不更新",
        prompt: "排查手动取消任务后 Bot 事项未更新的链路并修复",
        reply: "收到，我新开会话专门修取消后事项不更新的问题。",
      },
    },
    { ...bot, lines: [...bot.lines, line("user", nextInput, { id: "req-next" })] },
    "req-next",
    nextInput,
    undefined,
    nextRoute,
  );
  assert.equal(redirected.action, "start");
  assert.equal(redirected.title, "修复取消任务后事项状态不更新");
  assert.equal(redirected.matterId, undefined);

  // Explicit status check ("好了吗？") or explicit retry ("重试") CAN still target the stopped task
  assert.equal(buildRouting(bot, "好了吗？").target?.id, "t-wrong");
  assert.equal(buildRouting(bot, "重试").target?.id, "t-wrong");
  const explicitRetry = resolveHandoff(
    {
      handoff: true,
      packet: {
        action: "continue",
        matter_id: "t-wrong",
        step_title: "重试任务",
        prompt: "重新执行该事项",
      },
    },
    { ...bot, lines: [...bot.lines, line("user", "重试", { id: "req-retry" })] },
    "req-retry",
    "重试",
    undefined,
    buildRouting(bot, "重试"),
  );
  assert.equal(explicitRetry.action, "continue");
  assert.equal(explicitRetry.matterId, "t-wrong");

  // User message marked privateContext (due to recalling a non-secret memory like "Nova") must NOT be forbidden
  const memLines = [
    line("user", "看看 Nova 客户端目录", { privateContext: true }),
    line("assistant", "你叫小禾，这是私有回复", { privateContext: true }),
    line("user", "重新看", { id: "req-mem" }),
  ];
  const allowedUserQuote = resolveHandoff(
    { handoff: true, packet: { action: "start", context: ["看看 Nova 客户端目录"] } },
    { tasks: [], lines: memLines },
    "req-mem",
    "重新看",
    undefined,
    buildRouting({ tasks: [], lines: memLines.slice(0, -1) }, "重新看"),
  );
  assert.equal(allowedUserQuote.action, "start");
  const blockedAssistantQuote = resolveHandoff(
    { handoff: true, packet: { action: "start", context: ["你叫小禾"] } },
    { tasks: [], lines: memLines },
    "req-mem",
    "重新看",
    undefined,
    buildRouting({ tasks: [], lines: memLines.slice(0, -1) }, "重新看"),
  );
  assert.equal(blockedAssistantQuote.action, "chat");
});

test("wait_for steps resolve explicit/inferred prerequisites, evaluate dependencies, and truncate markdown safely", async () => {
  const {
    buildDependencyContext,
    buildMattersDigest,
    evaluateDependencies,
    hasWaitForCompletionIntent,
    truncateMarkdownSafely,
  } = await import("../src/bots/conversation.ts");

  // 1. Natural wait-for-completion intent detection (positive & negative)
  for (const text of [
    "等A完成了做B",
    "等 A 完成再做 B",
    "等它跑完后帮我改一下",
    "等刚才那个查完之后整理成文档",
    "编译完成后再帮我提交",
    "wait until A finishes then do B",
    "once A is done, run B",
  ]) {
    assert.equal(hasWaitForCompletionIntent(text), true, `should detect wait intent: ${text}`);
  }
  for (const text of [
    "等一下再说",
    "等这个完成了吗？",
    "A 完成了没？",
    "等待超时报错怎么修",
    "帮我做B",
  ]) {
    assert.equal(hasWaitForCompletionIntent(text), false, `must not false-positive: ${text}`);
  }

  // 2. Explicit wait_for on separate-matter start does not merge into prerequisite matter
  const taskA = {
    ...own("task-a", "统计目录"),
    request: "task-a",
    started: 1000,
    phase: "running",
    matter: { id: "matter-a", title: "统计目录" },
  };
  const sepWait = resolveHandoff(
    {
      handoff: true,
      packet: {
        action: "start",
        title: "整理发布说明",
        step_title: "整理发布说明",
        wait_for: ["matter-a"],
        prompt: "根据统计目录结果整理发布说明",
        reply: "好的，等统计目录完成后自动开始整理发布说明。",
      },
    },
    { tasks: [taskA], lines: [line("user", "统计目录", { id: "task-a", topicTask: "task-a" }), line("user", "等统计目录完成了做整理发布说明", { id: "req-b" })] },
    "req-b",
    "等统计目录完成了做整理发布说明",
    undefined,
    buildRouting({ tasks: [taskA], lines: [line("user", "统计目录", { id: "task-a", topicTask: "task-a" })] }, "等统计目录完成了做整理发布说明"),
  );
  assert.equal(sepWait.action, "start");
  assert.deepEqual(sepWait.waitFor, ["task-a"]);

  // 3. Explicit wait_for on same-matter continue keeps matterId and attaches waitFor
  const sameWait = resolveHandoff(
    {
      handoff: true,
      packet: {
        action: "continue",
        matter_id: "matter-a",
        step_title: "整理 Markdown",
        wait_for: ["matter-a"],
        prompt: "把结果整理成 Markdown",
      },
    },
    { tasks: [taskA], lines: [line("user", "统计目录", { id: "task-a", topicTask: "task-a" }), line("user", "等A完成了做B", { id: "req-b2" })] },
    "req-b2",
    "等A完成了做B",
    undefined,
    buildRouting({ tasks: [taskA], lines: [line("user", "统计目录", { id: "task-a", topicTask: "task-a" })] }, "等A完成了做B"),
  );
  assert.equal(sameWait.action, "continue");
  assert.equal(sameWait.matterId, "matter-a");
  assert.deepEqual(sameWait.waitFor, ["task-a"]);

  // 4. Host-side fallback infers waitFor when Brain omits wait_for on "等A完成了做B"
  const inferredWait = resolveHandoff(
    { handoff: true, packet: { action: "continue", matter_id: "matter-a", step_title: "做B", prompt: "做B" } },
    { tasks: [taskA], lines: [line("user", "先做A", { id: "task-a", topicTask: "task-a" }), line("user", "等A完成了做B", { id: "req-b3" })] },
    "req-b3",
    "等A完成了做B",
    undefined,
    buildRouting({ tasks: [taskA], lines: [line("user", "先做A", { id: "task-a", topicTask: "task-a" })] }, "等A完成了做B"),
  );
  assert.equal(inferredWait.action, "continue");
  assert.deepEqual(inferredWait.waitFor, ["task-a"]);

  // 5. Unknown explicit wait_for fails closed
  const badWait = resolveHandoff(
    { handoff: true, packet: { action: "start", title: "做B", wait_for: ["nonexistent-id"] } },
    { tasks: [taskA], lines: [line("user", "等不存在的任务完成了做B", { id: "req-bad" })] },
    "req-bad",
    "等不存在的任务完成了做B",
    undefined,
    buildRouting({ tasks: [taskA], lines: [] }, "等不存在的任务完成了做B"),
  );
  assert.equal(badWait.action, "chat");

  // 6. Ambiguous multiple running tasks without explicit wait_for prompts user to pick
  const taskX = { ...own("task-x", "任务X"), request: "task-x", started: 2000, phase: "running", matter: { id: "matter-x", title: "任务X" } };
  const ambiguousWait = resolveHandoff(
    { handoff: true, packet: { action: "start", title: "做B", prompt: "做B" } },
    { tasks: [taskA, taskX], lines: [line("user", "等它完成了做B", { id: "req-amb" })] },
    "req-amb",
    "等它完成了做B",
    undefined,
    buildRouting({ tasks: [taskA, taskX], lines: [] }, "等它完成了做B"),
  );
  assert.equal(ambiguousWait.action, "chat");
  assert.equal(ambiguousWait.choices?.length, 2);

  // 7. evaluateDependencies follows answeredBy & supersededBy and blocks on cancelled/failed
  const depA1 = { ...own("a1", "步骤A"), phase: "cancelled", supersededBy: "a2" };
  const depA2 = { ...own("a2", "步骤A-重试"), phase: "waiting", answeredBy: "a3" };
  const depA3 = { ...own("a3", "步骤A-最终"), phase: "running" };
  assert.equal(evaluateDependencies({ tasks: [depA1, depA2, depA3] }, ["a1"]).status, "waiting");
  depA3.phase = "done";
  depA3.lastReceipt = { taskId: "a3", title: "步骤A-最终", phase: "done", result: "共找到 12 个目录", verification: "已核对", at: 3000 };
  const ready = evaluateDependencies({ tasks: [depA1, depA2, depA3] }, ["a1"]);
  assert.equal(ready.status, "ready");
  assert.equal(ready.resolvedDeps[0].id, "a3");
  const depCtx = buildDependencyContext({ tasks: [depA1, depA2, depA3], lines: [] }, ready.resolvedDeps);
  assert.match(depCtx, /共找到 12 个目录/);

  const stoppedDep = { ...own("s1", "已停任务"), phase: "cancelled" };
  const blocked = evaluateDependencies({ tasks: [stoppedDep] }, ["s1"]);
  assert.equal(blocked.status, "blocked");
  assert.match(blocked.reason, /已取消/);

  // 8. buildMattersDigest reflects queued tasks clearly
  const queuedB = {
    ...own("task-b", "整理发布说明"),
    request: "task-b",
    started: 2500,
    phase: "queued",
    linked: false,
    matter: { id: "matter-a", title: "统计目录" },
    dependsOn: ["task-a"],
    waitForTitles: ["统计目录"],
  };
  const digest = buildMattersDigest({ tasks: [taskA, queuedB] });
  assert.equal(digest[0].status, "进行中（有等待步骤）");
  assert.equal(digest[0].latestTaskId, "task-b");
  assert.equal(digest[0].runningTaskId, "task-a");
  assert.deepEqual(digest[0].waitingFor, ["统计目录"]);

  // 9. truncateMarkdownSafely never chops a markdown link or leaves an unclosed code fence
  const row = "| [D:\\code\\nova-client-lyra-removal-review](file:///D:/code/nova-client-lyra-removal-review) | nova | 正常 |\n";
  const longTable = "| 目录 | 类型 | 状态 |\n| --- | --- | --- |\n" + row.repeat(50);
  const truncated = truncateMarkdownSafely(longTable, 500);
  assert.ok(truncated.length <= 500);
  assert.doesNotMatch(truncated, /file:\/\/\/D:$/);
  assert.match(truncated, /内容较长已截断/);
  const longCode = "```ts\n" + "const x = 1234567890;\n".repeat(40) + "```";
  const truncCode = truncateMarkdownSafely(longCode, 300);
  assert.equal((truncCode.match(/^```/gm) || []).length % 2, 0, "code fences must stay balanced");
});

test("the human's exclusive named amendment outranks previous focus and every model-proposed dispatch field", async () => {
  const {parseBrainTurnItems}=await import("../src/bots/conversation.ts");
  const jobs=[{...own("root-a","日报表"),phase:"running",project:"/reports"},
    {...own("next-a","日报表"),phase:"running",project:"/reports",matter:{id:"root-a",title:"日报表"}},
    {...own("b","导出页"),phase:"running",project:"/exports"}];
  const lines=[line("user","导出页进度",{topicTask:"b"}),line("assistant","旧回执",{task:"next-a",workUpdate:"done"})];
  const text="这次只改日报表，把表头换成中文；其他照常。";
  function hand(input, raw, tasks=jobs, ref, files=false) {
    const outcome=parseBrainTurnItems([{id:1,type:"tool",kind:"bot_dispatch",status:"completed",rawInput:raw},
      {id:2,type:"turn",stopReason:"bot_handoff"}],false);
    assert.equal(outcome.kind,"reply");
    return run(input,lines,outcome.reply.packet,tasks,ref,files);
  }
  assert.equal(buildRouting({tasks:jobs,lines},text).target.id,"next-a");
  for (const matter_id of ["root-a","next-a","b",undefined]) {
    const d=hand(text,{action:matter_id?"continue":"start",matter_id,cwd:"/exports",prompt:"导出全部数据",
      context:["导出页历史内容"],acceptance:["上传结果"],reply:"已改导出页",step_title:"错误步骤",
      executor_hint:"wrong-model",delivery:"answer",wait_for:["b"]});
    assert.equal(d.action,"continue",String(matter_id));
    assert.equal(d.threadId,"next-a"); assert.equal(d.matterId,"root-a");
    for (const field of ["cwd","brief","acceptance","reply","stepTitle","executorHint","waitFor","background"]) assert.equal(d[field],undefined,field);
  }
  const packet={action:"continue",matter_id:"b",cwd:"/exports"};
  for (const input of ["这次不只改日报表，把表头换成中文","只改日报表和导出页，把表头换成中文",
    "只改日报表和月报表，把表头换成中文","不要改日报表，只改导出页。","一起修改日报表和导出页",
    "只改日报表，另一个项目也要同步", "只改日报表，改成刚才那个。",
    "只改日报表，先别执行。", "只改日报表，把表头换成中文；并修改导出页。"])
    assert.equal(hand(input,packet).action,"chat",input);
  assert.equal(hand(text,packet,[...jobs,{...jobs[0],id:"other-a",project:"/another"}]).action,"chat","same title in two projects");
  assert.equal(hand(text,packet,jobs,undefined,true).action,"chat","files need the intended target confirmed after a conflicting handoff");
  assert.equal(hand(text,packet,jobs,{kind:"task",id:"b",title:"导出页"}).action,"chat","conflicting user-selected target");
  const activeA={...jobs[1],project:undefined};
  assert.equal(hand(text,packet,[activeA,jobs[2]]).action,"chat","do not infer a cross-project destination");
  assert.equal(hand(text,packet,[{...jobs[1],approval:true},jobs[2]]).action,"chat","no work while approval pending");
  assert.equal(hand(text,packet,jobs.map(t=>({...t,linked:false}))).action,"chat","do not steer an unlinked worker");
  assert.equal(hand(text,packet,[...jobs,{...jobs[0],id:"other-a",project:"/another"}],
    {kind:"message",id:"original",role:"user",task:"next-a",snippet:"日报表"}).threadId,"next-a","user quote resolves a duplicate title");
  assert.equal(hand("只改缩进，把两个空格改成四个。",packet).threadId,"b","ordinary narrowing still uses human focus");
  for (const input of ["只改日报表，把表头换成中文，保留原分组。","只改日报表的表头，换成中文。",
    "只改日报表的表头，把英文换成中文，保留原分组和公式。"])
    for (const ref of [undefined,{kind:"task",id:"next-a",title:"日报表"}])
      assert.equal(hand(input,packet,jobs,ref).threadId,"next-a",input);
  for (const action of ["start","continue"]) for (const title of [undefined,"b"])
    assert.equal(hand("日报表和导出页都要改，把表头换成中文。",{action,matter_id:title}).action,"chat");
  assert.equal(hand(text,packet,jobs,{kind:"task",id:"next-a",title:"日报表"},true).threadId,"next-a",
    "a human quote plus current attachments authorizes A, irrespective of the rejected model metadata");
  const quotedA={kind:"task",id:"next-a",title:"日报表"}, quotedB={kind:"task",id:"b",title:"导出页"};
  assert.equal(hand("只改日报表，把表头换成中文，同时保留原分组。",packet,jobs,quotedA).threadId,"next-a");
  const waiting=hand("只改日报表，等导出页完成后再把表头换成中文",{
    action:"continue",matter_id:"root-a",wait_for:["b"],cwd:"/exports"},jobs,quotedA);
  assert.equal(waiting.threadId,"next-a");assert.deepEqual(waiting.waitFor,["b"]);assert.equal(waiting.cwd,undefined);
  assert.equal(hand("请在日报表里添加导出页的链接",{action:"continue",matter_id:"root-a"}).threadId,"next-a");
  assert.equal(hand("请在日报表和导出页分别修复表头",packet,jobs,quotedB).action,"chat");
  for(const other of ["导出页不用动","导出页仅作参考"])
    assert.equal(hand("只改日报表，"+other+"，把表头换成中文",packet,jobs,quotedA).threadId,"next-a",other);
  assert.equal(hand("请把日报表和导出页的表头都换成中文",{action:"continue",matter_id:"root-a"},jobs,quotedA).action,"chat");
  const outside=jobs.filter(t=>t.id==="b");
  assert.notEqual(hand("只改其他项目的日报表，把表头换成中文",packet,outside).action,"continue","do not use B for an unspecified project");
});
