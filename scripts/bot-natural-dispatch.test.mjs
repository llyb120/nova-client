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
