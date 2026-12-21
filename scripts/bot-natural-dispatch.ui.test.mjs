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
        if(["继续补上边界测试","配置文件","继续核查附带的文档"].includes(input)){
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
  console.log("PASS Nova composer: advice/no dispatch + polite request/grounded worker prompt; paired Starlink host: new sessions grouped into one matter, attachment, replay, direct quick answer");
} finally {store.close();await browser?.close();await server.close();}
