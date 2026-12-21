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
