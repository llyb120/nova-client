// Real Nova composer + paired Starlink host request handler. Only native
// storage, provider replies and the relay transport use deterministic fixtures.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";
const server=await createServer({logLevel:"error",server:{host:"127.0.0.1",port:5198,strictPort:false}});
const store=testHostStore();
let browser;
try {
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH||(existsSync("/usr/bin/chromium")?"/usr/bin/chromium":undefined)});
  const page=await browser.newPage({viewport:{width:1280,height:840}});
  await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
  await page.exposeFunction("nativeBotStore",store.run);
  await page.addInitScript(nativeFixture);
  await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
  const fileA="app.json", fileB="test.toml", brief="保留原来的超时", accept="现有测试通过";
  const setup=`配置文件是 ${fileA}、${fileB}；${brief}；${accept}。`;
  const action="能把这两个配置文件改一下吗？",advice="这两个配置文件有必要改吗？";
  await page.evaluate(async({fileA,fileB,brief,accept,action,advice})=>{
    const api=window.__TAURI_INTERNALS__, base=api.invoke;
    const brains=new Map();
    window.intentPrompts=[];
    api.invoke=async(cmd,a={})=>{
      if(cmd==="create_thread" && a.botBrain){
        const t={...await base(cmd,a),id:crypto.randomUUID(),botBrain:true,items:[]};
        brains.set(t.id,t);return structuredClone(t);
      }
      if(cmd==="get_thread" && brains.has(a.threadId))return structuredClone(brains.get(a.threadId));
      if(cmd==="send_prompt" && brains.has(a.threadId)){
        const t=brains.get(a.threadId),input=a.text.slice(a.text.lastIndexOf("【用户消息】")).split("\n").at(-1);
        const push=item=>t.items.push({id:t.items.length+1,...item});
        push({type:"user",text:a.text});
        window.intentPrompts.push({input,text:a.text});
        const call=(kind,rawInput)=>{
          push({type:"tool",kind,status:"completed",rawInput});
          push({type:"turn",stopReason:"bot_handoff"});
        };
        if(input==="持续运行登录检查") {
          call("bot_dispatch",{action:"start",title:"登录检查",step_title:"检查登录状态"});
        } else if(input==="持续运行索引检查") {
          call("bot_dispatch",{action:"start",title:"索引检查",step_title:"检查索引"});
        } else if(input==="用 Lyra 写一份说明") {
          call("bot_dispatch",{action:"start",title:"使用说明",step_title:"撰写文档"});
        } else if(input==="解释下两种模式的区别") {
          call("bot_ask",{question:"想先了解哪个？",options:["用 Lyra","用 Codex"]});
        } else if(input==="用 Lyra") {
          push({type:"assistant",text:"这是模式介绍。"});
          push({type:"turn",stopReason:"end_turn"});
        } else if(input==="等登录检查完成后只查日志，不要改代码") {
          call("bot_dispatch",{action:"start",title:"日志调查",delivery:"answer",executor_hint:"unknown-model-zzz",
            wait_for:[window.loginCheck],cwd:"/synthetic",prompt:"调查登录日志，按时间排列"});
        } else if(input==="导出本周数据") {
          call("bot_ask",{question:"导出格式？",options:["CSV","JSON"]});
        } else if(input==="CSV") {
          call("bot_ask",{question:"选择编码",options:["UTF-8","GBK"]});
        } else if(input==="UTF-8") {
          // The answer belongs to a new request. A stale matter ID must not
          // cancel the unrelated check running in the background.
          call("bot_dispatch",{action:"continue",matter_id:window.loginCheck,title:"导出数据",step_title:"生成表格"});
        } else if(["继续补上边界测试","配置文件","继续核查附带的文档"].includes(input)){
          push({type:"tool",kind:"bot_dispatch",status:"completed",rawInput:{action:"continue"}});
          push({type:"turn",stopReason:"bot_handoff"});
        } else if(input===action || input==="能再把默认值统一一下吗？"){
          push({type:"tool",toolCallId:"typed",kind:"bot_dispatch",title:"Lyra / delegate_work",status:"completed",
            rawInput:input===action?{action:"start",context:[fileA,fileB,brief],acceptance:[accept]}:{action:"continue"}});
          push({type:"turn",stopReason:"bot_handoff"});
        } else {
          if(input==="按前面讨论的范围，把平台配置也一起改掉吧。"){ push({type:"tool",kind:"bot_dispatch",status:"completed",rawInput:{action:"start",context:["old-task-no-longer-in-scope"]}});push({type:"turn",stopReason:"bot_handoff"});return; }
          const read=input==="帮我看看这个小配置里写了什么";
          push({type:"assistant",text:read?"mode=local":input===advice?"没必要改，两个配置现在一致。":"明白。"});
          push({type:"turn",stopReason:read?"bot_quick_answer":"end_turn"});
        }
        return;
      }
      return base(cmd,a);
    };
  },{fileA,fileB,brief,accept,action,advice});
  const id=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),id=crypto.randomUUID();
    await rt.createBot("自然派单测试",id);
    await rt.saveBot({name:"自然派单测试",remember:false,profile:{cwd:"/synthetic",freshScratch:false,roam:null,quote:"",agentKind:"lyra",model:"test/worker",mode:"build",reasoningEffort:""}},id,rt.bots().find(b=>b.id===id).revision);
    rt.select(id);return id;
  });
  const composer=page.getByLabel("Bot 消息",{exact:true});
  const sendDesktop=async(s,answer)=>{
    await composer.fill(s);await composer.press("Enter");
    if(answer)await page.locator(".bot-panel .bot-history").getByText(answer,{exact:true}).last().waitFor();
  };
  await sendDesktop(setup,"明白。");await sendDesktop(advice,"没必要改，两个配置现在一致。");
  assert.equal(await page.evaluate(()=>window.calls.filter(c=>c.botLink).length),0);
  await sendDesktop(action);
  await page.waitForFunction(()=>window.calls.some(c=>c.cmd==="create_thread" && c.botLink));
  const work=await page.evaluate(()=>window.calls.find(c=>c.botLink).botLink.requestId);
  await page.waitForFunction(id=>window.calls.some(c=>c.cmd==="send_prompt" && c.threadId===id),work);
  const start=await page.evaluate(id=>window.calls.find(c=>c.cmd==="send_prompt" && c.threadId===id).text,work);
  for(const quote of [action,fileA,fileB,brief,accept])assert.ok(start.includes(quote),quote);
  assert.doesNotMatch(start,/没必要改，两个配置现在一致|明白。/);

  await page.waitForFunction(async id=>{
    const rt=await import("/src/bots/runtime.ts");
    return rt.bots().find(b=>b.id===id).tasks[0].phase==="done";
  },id);
  const countBefore=await page.locator(".bot-history article").count();
  await sendDesktop("好了吗？");
  await page.waitForFunction(async id=>{
    const rt=await import("/src/bots/runtime.ts");
    return rt.bots().find(b=>b.id===id).lines.at(-1)?.text.includes("已完成交付");
  },id);
  await page.waitForFunction(n=>document.querySelectorAll(".bot-history article").length>=n+2,countBefore);
  const history=await page.evaluate(async id=>(await import("/src/bots/runtime.ts")).bots().find(b=>b.id===id).lines,id);
  assert.equal(history.filter(l=>l.workUpdate==="dispatch").length,0,"no duplicate acknowledgment on immediate completion");
  assert.equal(history.at(-2).topicTask,work);
  assert.match(history.at(-1).text,/完成/);
  // Start from the mobile transport's claim/ack/read boundary, not sendLocal.
  const remote=await page.evaluate(async({id,work})=>{
    const rt=await import("/src/bots/runtime.ts");
    const idle=async()=>{for(let i=0;i<500;i++){if(!rt.bots().find(b=>b.id===id)?.pending){await new Promise(r=>setTimeout(r,20));return;}await new Promise(r=>setTimeout(r,10));}throw Error("host did not settle");};
    await idle();
    const request=crypto.randomUUID(),read=()=>window.viewerBotAction({kind:"read",id});
    const options={kind:"send",id,request,revision:(await read()).bot.revision,text:"能再把默认值统一一下吗？",images:[{name:"example.txt",mimeType:"text/plain",data:"dGVzdA=="}]};
    const ack=await window.viewerBotAction(options);await idle();
    const again=await window.viewerBotAction(options);await idle();
    const workInputs=window.calls.filter(c=>c.cmd==="send_prompt" && window.calls.some(t=>t.botLink?.requestId===c.threadId));
    const readReq={kind:"send",id,revision:(await read()).bot.revision,request:crypto.randomUUID(),text:"帮我看看这个小配置里写了什么",images:[]};
    await window.viewerBotAction(readReq);await idle();
    return {ack,again,workInputs,tasks:(await read()).bot.tasks,starts:window.calls.filter(c=>c.botLink).length,tail:(await read()).bot.lines.at(-1).text};
  },{id,work});
  assert.equal(remote.ack,true);assert.equal(remote.again,true);assert.equal(remote.starts,2);assert.equal(remote.workInputs.length,2);
  assert.notEqual(remote.workInputs[1].threadId,work);
  assert.deepEqual(remote.tasks.map(t=>t.matter.id),[work,work]);
  for(const value of [action,fileA,fileB,brief,accept]) assert.ok(remote.workInputs[1].text.includes(value),value);
  assert.ok(remote.tasks.every(t=>!("sourceNotes" in t)),"host-only handoff notes stay on the host");
  assert.equal(remote.workInputs[1].images[0].data,"dGVzdA==");assert.match(remote.workInputs[1].text,/能再把默认值统一一下吗/);
  assert.equal(remote.tail,"mode=local");
  await sendDesktop("按前面讨论的范围，把平台配置也一起改掉吧。","我没能确定你指的是哪一项。能给我一个关键词吗？");
  assert.equal(await page.evaluate(()=>window.calls.filter(c=>c.botLink).length),2,"text fallback must not leak another work brief");
  const choices = await page.evaluate(async({id,work})=>{
    const rt=await import("/src/bots/runtime.ts");
    const inputs=()=>window.calls.filter(c=>c.cmd==="send_prompt" && window.calls.some(t=>t.botLink?.requestId===c.threadId));
    const tail=()=>rt.bots().find(b=>b.id===id).lines.at(-1);
    await rt.send(id,"先聊下天文学");
    await rt.send(id,"继续补上边界测试");
    const question=tail();
    await rt.send(id,"配置文件");
    const forwarded=inputs().at(-1);
    await rt.send(id,"换个话题");
    await rt.send(id,"继续核查附带的文档",undefined,crypto.randomUUID(),[{name:"sample.txt",mimeType:"text/plain",data:"YQ=="}]);
    const opt=tail().routeChoices.candidates[0];
    await rt.send(id,"继续核查附带的文档",undefined,crypto.randomUUID(),[],opt);
    return {question, forwarded, count:inputs().length, missing:tail()};
  },{id,work});
  assert.equal(choices.question.routeChoices.candidates.length,1);
  assert.equal(choices.question.routeChoices.candidates[0].id,remote.workInputs[1].threadId);
  assert.equal(choices.forwarded.displayText,"继续补上边界测试","a named choice forwards the unresolved goal, not the name");
  assert.equal(choices.count,3);
  assert.match(choices.missing.text,/附件/);
  const intent=await page.evaluate(async id=>{
    const rt=await import("/src/bots/runtime.ts");
    const state=()=>rt.bots().find(b=>b.id===id);
    const startCount=state().tasks.length;
    const send=text=>rt.send(id,text);
    await send("持续运行登录检查");
    window.loginCheck=state().tasks.at(-1).id;
    await send("用 Lyra 写一份说明");
    await send("解释下两种模式的区别");
    await send("用 Lyra");
    const explanation=state().lines.at(-1).text;
    await send("导出本周数据");
    await send("CSV");
    await send("UTF-8");
    const tasks=state().tasks.slice(startCount);
    const final=window.calls.find(c=>c.cmd==="send_prompt" && c.threadId===tasks.at(-1).id);
    const prompt=window.intentPrompts.find(p=>p.input==="用 Lyra 写一份说明")?.text;
    return {tasks,explanation,prompt,work:final?.text,cancelled:window.calls.some(c=>c.cmd==="cancel_turn" && c.threadId===window.loginCheck)};
  },id);
  assert.equal(intent.tasks.length,3);
  assert.equal(intent.tasks[0].phase,"running");
  assert.equal(intent.cancelled,false);
  assert.equal(new Set(intent.tasks.map(t=>t.matter.id)).size,3);
  assert.match(intent.prompt,/持续运行登录检查/);
  assert.equal(intent.explanation,"这是模式介绍。");
  for(const part of ["导出本周数据","CSV","UTF-8"]) assert.ok(intent.work.includes(part),part);
  assert.doesNotMatch(intent.work,/登录检查|使用说明/);
  const resumed=await page.evaluate(async id=>{
    const rt=await import("/src/bots/runtime.ts");
    const state=()=>rt.bots().find(b=>b.id===id);
    const text="等登录检查完成后只查日志，不要改代码";
    await rt.send(id,text);
    const card=state().lines.at(-1);
    const before=await window.viewerBotAction({kind:"read",id});
    const option=card.askForm?.fields[0]?.options?.[0]?.value;
    if(!option) throw Error(JSON.stringify(card));
    await rt.send(id,option);
    return {text,choice:card.askPurpose,task:state().tasks.at(-1),pending:state().pendingExecutor,
      projected:before.bot.pendingExecutor,prerequisite:window.loginCheck};
  },id);
  assert.equal(resumed.choice,"executor");
  assert.equal(resumed.task.phase,"queued");
  assert.equal(resumed.task.queuedSpec.background,true);
  assert.equal(resumed.task.queuedSpec.input,resumed.text);
  assert.ok(resumed.task.sourceNotes.includes(resumed.text));
  assert.equal(resumed.task.queuedSpec.cwd,"/synthetic");
  assert.match(resumed.task.queuedSpec.brief,/按时间排列/);
  assert.deepEqual(resumed.task.dependsOn,[resumed.prerequisite]);
  assert.equal(resumed.projected,undefined);
  assert.equal(resumed.pending,undefined);
  const stop=await page.evaluate(async id=>{
    const rt=await import("/src/bots/runtime.ts");
    const state=()=>rt.bots().find(b=>b.id===id);
    const pending=state().tasks.at(-1);
    const send=(text,ref,key=crypto.randomUUID())=>rt.send(id,text,undefined,key,[],ref);
    await send("取消等待");
    const waitPhase=state().tasks.find(t=>t.id===pending.id)?.phase;
    await send("持续运行索引检查");
    const second=state().tasks.at(-1);
    const count=state().tasks.length;
    await send("换个话题");
    await send("你先停止吧");
    const choice=state().lines.at(-1).routeChoices;
    if(!choice?.stop) throw Error(JSON.stringify(state().lines.at(-1)));
    const candidate=choice.candidates.find(c=>c.id===second.id);
    const key=crypto.randomUUID();
    await send("你先停止吧",candidate,key);
    await send("你先停止吧",candidate,key);
    return {
      waitPhase, choices:choice.candidates.map(c=>c.id), added:state().tasks.length-count,
      primary:state().tasks.find(t=>t.id===window.loginCheck)?.phase,
      second:state().tasks.find(t=>t.id===second.id)?.phase,
      cancelled:window.calls.filter(c=>c.cmd==="cancel_turn" && c.threadId===second.id).length,
    };
  },id);
  assert.equal(stop.waitPhase,"cancelled");
  assert.equal(stop.choices.length,2);
  assert.equal(stop.added,0);
  assert.equal(stop.primary,"running");
  assert.equal(stop.second,"cancelled");
  assert.equal(stop.cancelled,1);
  console.log("PASS natural stop handles queued, disambiguated and replayed requests without cancelling unrelated work");
  console.log("PASS executor choice retains read-only request, project and prerequisite without exposing host notes");
  console.log("PASS independent work with explicit model, conversational model answer, multi-round clarification and stale matter isolation");
  console.log("PASS Nova composer: advice/no dispatch + polite request/grounded worker prompt; paired Starlink host: new sessions grouped into one matter, attachment, replay, direct quick answer");
} finally {store.close();await browser?.close();await server.close();}
