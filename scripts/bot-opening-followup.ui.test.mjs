// Real Nova runtime/composer host entry, controlled native bridge and provider.
// Uses the existing compiled SQLite fixture when BOT_STORE_FIXTURE is supplied;
// the fallback Map is explicitly synthetic and tests only actual frontend routing.
import assert from "node:assert/strict";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";

const server=await createServer({logLevel:"error",server:{host:"127.0.0.1",port:5197,strictPort:false}});
const store=testHostStore();
const scenario=process.argv[2]||"normal";
assert.ok(["normal","fast","failed","denied","independent"].includes(scenario),"known controlled scenario");
let browser;
try {
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH,headless:true});
  const page=await browser.newPage({viewport:{width:1280,height:840}});
  await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
  await page.exposeFunction("nativeBotStore",store.run);
  await page.addInitScript(nativeFixture);
  await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
  const result=await page.evaluate(async scenario=>{
    const rt=await import("/src/bots/runtime.ts");
    const bot=await rt.prepareBotCreate(),firstId=crypto.randomUUID(),nextId=crypto.randomUUID(),otherId=crypto.randomUUID();
    const firstText=scenario==="fast"?"检查索引并列出结果":"持续运行索引检查",nextText="继续",otherText="持续运行日志归档";
    const timeout=(p,label,ms=6000)=>Promise.race([p,new Promise((_,fail)=>setTimeout(()=>fail(Error(label)),ms))]);
    const until=async(fn,label,ms=6000)=>{
      const end=performance.now()+ms;
      do {const value=fn();if(value)return value;await new Promise(r=>setTimeout(r,10));}while(performance.now()<end);
      throw Error(label);
    };
    await rt.createBot("启动预约期间的普通补充",bot);
    const state=()=>rt.bots().find(b=>b.id===bot);
    await rt.saveBot({name:"启动预约期间的普通补充",remember:false,profile:{
      cwd:"/synthetic",freshScratch:false,roam:null,quote:"",agentKind:"lyra",model:"test/worker",mode:"build",reasoningEffort:""
    }},bot,state().revision);
    rt.select(bot);
    const api=window.__TAURI_INTERNALS__,base=api.invoke,brains=new Map(),brainTurns=[];
    const opening=Promise.withResolvers(),ready=Promise.withResolvers(),proposal=Promise.withResolvers();
    let released=false;
    const createsBeforeRelease=[],nativeCreateAttempts=[],claimAttempts=[];
    api.invoke=async(cmd,a={})=>{
      if(cmd==="create_thread" && a.botBrain){
        const initial=await base(cmd,a);
        const t={...initial,botBrain:true,items:[],running:false};
        brains.set(t.id,t);return structuredClone(t);
      }
      if(cmd==="get_thread" && brains.has(a.threadId))return structuredClone(brains.get(a.threadId));
      if(cmd==="send_prompt" && brains.has(a.threadId)){
        const t=brains.get(a.threadId),input=a.text.slice(a.text.lastIndexOf("【用户消息】")).split("\n").at(-1);
        const push=item=>t.items.push({id:t.items.length+1,...item});
        push({type:"user",text:a.text});
        brainTurns.push(input);
        const handoff=input===firstText?{action:"start",title:"索引检查",prompt:firstText}
          :input===nextText?{action:"continue",matter_id:firstId,step_title:"继续索引检查",prompt:nextText}
          :input===otherText?{action:"start",title:"日志归档",prompt:otherText}:null;
        if(!handoff)throw Error("unexpected controlled provider input: "+input);
        push({type:"tool",kind:"bot_dispatch",status:"completed",rawInput:handoff});
        push({type:"turn",stopReason:"bot_handoff"});
        if(input===nextText)proposal.resolve();
        return;
      }
      if(cmd==="create_thread" && a.botLink?.botId===bot){
        nativeCreateAttempts.push(a.botLink.requestId);
        if(!released)createsBeforeRelease.push(a.botLink.requestId);
        if(a.botLink.requestId===firstId){
          opening.resolve();await ready.promise;
          if(scenario==="failed")throw Error("模型配置不可用，请检查 Bot 的模型选择");
        }
      }
      if(cmd==="claim_bot_input" && a.botId===bot){
        claimAttempts.push({threadId:a.threadId,requestId:a.requestId});
        if(scenario==="denied" && a.threadId===firstId && a.requestId===nextId)throw Error("cross-bot work");
      }
      return base(cmd,a);
    };
    try {
      const first=rt.send(bot,firstText,undefined,firstId);
      await timeout(opening.promise,"first real work reservation did not reach native create");
      const phase=state().tasks.find(t=>t.id===firstId);
      const before={phase:phase?.phase,linked:phase?.linked,taskCount:state().tasks.length};
      const next=scenario==="independent"?undefined:rt.send(bot,nextText,undefined,nextId);
      if(next)await timeout(proposal.promise,"same-matter follow-up did not reach controlled provider");
      // The independent message must be accepted durably even if the second
      // request is waiting for the original worker to finish starting.
      let accepted=false;
      const other=rt.send(bot,otherText,undefined,otherId,[],undefined,()=>{accepted=true;});
      await timeout(other,"unrelated input acceptance blocked behind worker startup");
      const durableBefore=await window.nativeBotStore({kind:"read",id:bot});
      // The old path can complete independently of the blocked first create.
      // The desired path cannot execute same-matter input before the original exists.
      if(scenario==="independent")await until(()=>createsBeforeRelease.includes(otherId),"independent work did not dispatch while original reservation opened");
      const nextBeforeRelease=next?await Promise.race([next.then(v=>({settled:true,value:v})),new Promise(r=>setTimeout(()=>r({settled:false}),800))]):null;
      const beforeRelease=structuredClone({accepted,creates:createsBeforeRelease,
        taskCount:state().tasks.length,tasks:state().tasks.map(t=>({id:t.id,request:t.request,phase:t.phase,matter:t.matter?.id})),
        durableInput:durableBefore?.bot?.inbox?.some(q=>q.id===otherId)||durableBefore?.bot?.lines?.some(l=>l.id===otherId)});
      released=true;ready.resolve();
      await timeout(Promise.allSettled([first,...(next?[next]:[]),other]),"dispatch promises did not settle");
      const expectsAppend=scenario==="normal"||scenario==="fast";
      await until(()=>state().tasks.some(t=>t.id===otherId)&&(!expectsAppend||state().tasks.some(t=>t.request===nextId)),"all accepted routes did not settle");
      await until(()=>!state().pending&&!state().inbox?.length,"accepted independent request did not drain");
      // Poll result delivery from the actual fixture's persisted worker turn
      // (bot_work_status), not a hand-created receipt on the Bot.
      const deliveryDeadline=performance.now()+3000;
      while(expectsAppend&&performance.now()<deliveryDeadline && !state().tasks.some(t=>t.request===nextId&&t.lastReceipt))await new Promise(r=>setTimeout(r,40));
      const calls=window.calls.filter(c=>c.botLink?.botId===bot||[firstId,nextId,otherId].includes(c.threadId));
      return {scenario,bot,firstId,nextId,otherId,before,beforeRelease,nextBeforeRelease,brainTurns,nativeCreateAttempts,claimAttempts,
        tasks:state().tasks.map(t=>({id:t.id,request:t.request,phase:t.phase,linked:t.linked,matter:t.matter?.id,priorRequests:t.priorRequests,receipt:t.lastReceipt})),
        lines:state().lines.map(l=>({id:l.id,role:l.role,text:l.text,topicTask:l.topicTask,task:l.task,workUpdate:l.workUpdate})),
        calls:calls.map(c=>({cmd:c.cmd,threadId:c.threadId,requestId:c.requestId,botLink:c.botLink,text:c.text}))};
    } finally {released=true;ready.resolve();api.invoke=base;}
  },scenario);
  console.log(JSON.stringify({storage:process.env.BOT_STORE_FIXTURE?"compiled native SQLite":"synthetic Map",...result},null,2));
  assert.deepEqual(result.before,{phase:"starting",linked:false,taskCount:1});
  assert.equal(result.beforeRelease.accepted,true);
  assert.equal(result.beforeRelease.durableInput,true,"independent input must be persisted before startup completes");
  const expectsAppend=scenario==="normal"||scenario==="fast";
  assert.deepEqual(result.brainTurns,scenario==="independent"?["持续运行索引检查","持续运行日志归档"]:[scenario==="fast"?"检查索引并列出结果":"持续运行索引检查","继续","持续运行日志归档"]);
  const creates=result.calls.filter(c=>c.cmd==="create_thread"&&c.botLink);
  assert.deepEqual(result.nativeCreateAttempts.sort(),[result.firstId,result.otherId].sort(),"same work was canceled/recreated while original native reservation opened");
  assert.deepEqual(creates.map(c=>c.botLink.requestId).sort(),(scenario==="failed"?[result.otherId]:[result.firstId,result.otherId]).sort());
  assert.equal(result.calls.filter(c=>c.cmd==="cancel_turn"&&c.threadId===result.firstId).length,0);
  assert.equal(result.tasks.length,2,"one existing matter and one truly independent matter");
  const original=result.tasks.find(t=>t.id===result.firstId),independent=result.tasks.find(t=>t.id===result.otherId);
  assert.equal(original.matter,result.firstId);
  assert.equal(independent.matter,result.otherId);
  if(scenario==="independent"){
    assert.ok(result.beforeRelease.creates.includes(result.otherId),"truly independent worker starts before the first reservation finishes");
    assert.equal(original.request,result.firstId);
  }else{
    assert.deepEqual(result.beforeRelease.creates,[result.firstId],"no replacement worker before original creation");
    assert.equal(result.nextBeforeRelease.settled,false,"ordinary follow-up awaits existing launch, not another worker");
  }
  if(expectsAppend){
    assert.equal(original.request,result.nextId);
    assert.equal(result.calls.filter(c=>c.cmd==="claim_bot_input"&&c.threadId===result.firstId&&c.requestId===result.nextId).length,1);
    assert.equal(result.calls.filter(c=>c.cmd==="send_prompt"&&c.threadId===result.firstId).length,2);
    assert.equal(original.phase,"done");
    assert.ok(original.receipt,"actual synthetic worker completion must be delivered");
  }else{
    assert.equal(original.request,result.firstId);
    assert.equal(result.calls.filter(c=>c.cmd==="send_prompt"&&c.threadId===result.firstId).length,scenario==="failed"?0:1);
    assert.equal(result.claimAttempts.length,scenario==="denied"?1:0,"no invented claim while original worker is unavailable");
    if(scenario==="failed")assert.ok(["failed","interrupted"].includes(original.phase),"failed start cannot be mistaken for delivered");
    if(scenario==="denied")assert.equal(original.phase,"running");
  }
  console.log("PASS "+scenario+": correct native reservation ownership, durable independent message, no replacement or replay");
} finally {
  store.close();
  await browser?.close();
  await server.close();
}
