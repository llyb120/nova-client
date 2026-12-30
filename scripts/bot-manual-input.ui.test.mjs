// Actual local and paired-host send entry, controlled provider/native bridge.
// No service credentials, real user configuration or non-loopback requests.
import assert from "node:assert/strict";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";

const server=await createServer({logLevel:"error",server:{host:"127.0.0.1",port:5195,strictPort:false}});
const store=testHostStore();
let browser;
try {
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH,headless:true});
  const page=await browser.newPage({viewport:{width:1280,height:840}});
  page.setDefaultNavigationTimeout(120000);
  await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
  await page.exposeFunction("nativeBotStore",store.run);
  await page.addInitScript(nativeFixture);
  await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
  const result=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts");
    const bot=await rt.prepareBotCreate(),chatId=crypto.randomUUID(),holdId=crypto.randomUUID(),remoteId=crypto.randomUUID(),workerId=crypto.randomUUID(),immediateId=crypto.randomUUID(),queueId=crypto.randomUUID(),denyId=crypto.randomUUID(),followId=crypto.randomUUID(),quoteId=crypto.randomUUID();
    const chat="解释文档里的 token=synthetic-manual-fixture 和 <think>literal-example-only</think> 标签，不执行操作。";
    const hold="请介绍测试状态";
    const remote="请解释 password=synthetic-paired-fixture 的数据格式。";
    const worker="持续运行索引检查";
    const immediate="请新建独立文档核查，使用 token=synthetic-immediate-fixture 这个测试占位。";
    const queue="等索引检查完成后，执行独立的日志核查，使用 token=synthetic-queued-fixture 这个测试占位。";
    const denied="等索引检查完成后，再做独立审计，使用 token=synthetic-denied-fixture 这个测试占位。";
    const quote="请解释上面的文档用途，不做任何工作。";
    const follow="补充索引检查，核对 password=synthetic-followup-fixture 这个测试占位。";
    const wait=(p,label,ms=10000)=>Promise.race([p,new Promise((_,fail)=>setTimeout(()=>fail(Error(label)),ms))]);
    const until=async(fn,label,ms=15000)=>{const end=performance.now()+ms;do{const v=fn();if(v)return v;await new Promise(r=>setTimeout(r,20));}while(performance.now()<end);throw Error(label);};
    await rt.createBot("手动输入隐私界限",bot);
    const state=()=>rt.bots().find(b=>b.id===bot);
    await rt.saveBot({name:"手动输入隐私界限",remember:true,brain:{mode:"lyra",profile:{cwd:"/synthetic",agentKind:"lyra",model:"test/manual",mode:"build",reasoningEffort:""}},profile:{cwd:"/synthetic",freshScratch:false,roam:null,quote:"",agentKind:"lyra",model:"test/worker",mode:"build",reasoningEffort:""}},bot,state().revision);
    rt.select(bot);
    const api=window.__TAURI_INTERNALS__,base=api.invoke,brains=new Map(),brainTurns=[],summaries=[];
    const entered=Promise.withResolvers(),release=Promise.withResolvers();
    let revokeSource=false;
    api.invoke=async(cmd,a={})=>{
      if(cmd==="personal_bot_store"&&a.op?.kind==="line"&&a.op.line===denyId&&revokeSource)
        return {id:denyId,role:"assistant",text:denied}; // a non-human row must never authorize automatic replay
      if(cmd==="personal_bot_summarize"){summaries.push(a.input);return '{"memories":[]}';}
      if(cmd==="create_thread"&&a.botBrain){
        const t={...await base(cmd,a),botBrain:true,items:[],running:false};brains.set(t.id,t);return structuredClone(t);
      }
      if(cmd==="get_thread"&&brains.has(a.threadId))return structuredClone(brains.get(a.threadId));
      if(cmd==="send_prompt"&&brains.has(a.threadId)){
        const t=brains.get(a.threadId),input=a.text.slice(a.text.lastIndexOf("【用户消息】\n")+"【用户消息】\n".length);
        const push=item=>t.items.push({id:t.items.length+1,...item});push({type:"user",text:a.text});
        brainTurns.push({input,text:a.text,model:t.model});
        const proposal=input===worker?{action:"start",title:"索引检查",step_title:"检查索引"}
          :input===immediate?{action:"start",title:"文档核查",step_title:"核查文档"}
          :input===queue?{action:"start",title:"日志核查",step_title:"核查日志",wait_for:[workerId]}
          :input===denied?{action:"start",title:"独立审计",step_title:"审计",wait_for:[workerId]}
          :input===follow?{action:"continue",matter_id:workerId}:null;
        if(proposal){
          push({type:"tool",kind:"bot_dispatch",status:"completed",rawInput:proposal});
          push({type:"turn",stopReason:"bot_handoff"});return;
        }
        if(input===hold){entered.resolve();await release.promise;}
        push({type:"assistant",text:"<think>assistant-private-example</think>这是文档解释。"});push({type:"turn",stopReason:"end_turn"});
        return;
      }
      return base(cmd,a);
    };
    try {
      // This first exact manual send is rejected by the original product.
      const accepted=await wait(rt.send(bot,chat,undefined,chatId),"manual send timed out");
      await until(()=>state().lines.some(l=>l.id===chatId)&&!state().pending,"manual message not accepted");
      const held=rt.send(bot,hold,undefined,holdId);
      await wait(entered.promise,"first model turn did not begin");
      const paired=await window.viewerBotAction({kind:"send",id:bot,revision:state().revision,text:remote,request:remoteId,images:[]});
      const stored=await window.nativeBotStore({kind:"read",id:bot});
      const queuedDuringHold=stored.bot.inbox?.some(q=>q.id===remoteId&&q.text===remote);
      release.resolve();await wait(held,"held turn did not complete");
      await until(()=>state().lines.some(l=>l.id===remoteId)&&!state().pending&&!state().inbox?.length,"accepted paired input did not replay");
      const directWork=await rt.send(bot,immediate,undefined,immediateId);
      await until(()=>state().tasks.some(t=>t.id===immediateId&&t.linked),"private immediate worker missing");
      const first=await rt.send(bot,worker,undefined,workerId);
      await until(()=>state().tasks.some(t=>t.id===workerId&&t.linked&&t.phase==="running"),"primary worker missing");
      const queued=await rt.send(bot,queue,undefined,queueId);
      await until(()=>state().tasks.some(t=>t.id===queueId&&t.phase==="queued"),"dependent user request was not queued");
      await rt.send(bot,denied,undefined,denyId);
      await until(()=>state().tasks.some(t=>t.id===denyId&&t.phase==="queued"),"second dependent request not queued");
      revokeSource=true;
      const followUp=await rt.send(bot,follow,undefined,followId,[],{kind:"task",id:workerId,title:"索引检查"});
      await until(()=>state().tasks.some(t=>t.id===workerId&&t.request===followId)&&state().tasks.some(t=>t.id===queueId&&t.phase!=="queued"),"same worker or queued task did not resume");
      await until(()=>state().tasks.some(t=>t.id===denyId&&t.phase==="interrupted"),"lost human source did not prevent launch");
      await until(()=>!state().pending&&!state().inbox?.length,"pending work inputs remained");
      // Selecting a new chat model seeds only safe previous conversation.
      const nextSettings={name:"手动输入隐私界限",remember:true,brain:{mode:"lyra",profile:{cwd:"/synthetic",agentKind:"lyra",model:"test/light",mode:"build",reasoningEffort:""}},profile:{cwd:"/synthetic",freshScratch:false,roam:null,quote:"",agentKind:"lyra",model:"test/worker",mode:"build",reasoningEffort:""}};
      // A worker receipt can commit between rendering settings and saving.
      // Retry only the fixture's explicit settings selection against the new revision.
      for(let attempt=0;;attempt++){
        try{await rt.saveBot(nextSettings,bot,state().revision);break;}
        catch(e){if(attempt>=4||!String(e).includes("Bot 已变化"))throw e;await new Promise(r=>setTimeout(r,100));}
      }
      await rt.send(bot,quote,undefined,quoteId,[],{kind:"message",id:chatId,role:"user",snippet:chat});
      await until(()=>state().lines.some(l=>l.id===quoteId)&&!state().pending,"quoted new brain turn not settled");
      // Wait for the ordinary safe memory request to demonstrate that the
      // guard didn't turn all memory extraction off.
      await until(()=>summaries.length>0,"safe automatic memory extraction did not run");
      const calls=window.calls;
      const prompts=calls.filter(c=>c.cmd==="send_prompt"&&[workerId,queueId,immediateId].includes(c.threadId));
      const quoteTurn=brainTurns.find(t=>t.input===quote);
      const info={accepted,paired,directWork,first,queued,followUp,queuedDuringHold,
        nativeMetadataSafe:calls.filter(c=>c.cmd==="create_thread"&&c.botLink?.botId===bot).every(c=>
          c.botLink.requestId===workerId?c.botLink.safeTitle===worker:
          c.botLink.safeTitle==="工作任务"),
        lostSourceBlocked:state().tasks.some(t=>t.id===denyId&&t.phase==="interrupted"),
        labelsSafe:state().tasks.every(t=>!JSON.stringify([t.title,t.stepTitle,t.matter]).includes("synthetic-")),
        newBrainNoPrivateHistory:quoteTurn?.model==="test/light"&&!quoteTurn.text.includes("synthetic-manual-fixture")&&!quoteTurn.text.includes("literal-example-only"),
        manualExact:brainTurns.some(t=>t.input===chat&&t.model==="test/manual"),
        pairedExact:brainTurns.some(t=>t.input===remote&&t.model==="test/manual"),
        privateModelReplyRemoved:!state().lines.some(l=>l.role==="assistant"&&l.text.includes("assistant-private-example")),
        rawUserStored:state().lines.some(l=>l.id===chatId&&l.text===chat),
        rawPrivateWork:prompts.some(c=>c.threadId===workerId&&c.text.includes(follow))&&prompts.some(c=>c.threadId===queueId&&c.text.includes(queue))&&prompts.some(c=>c.threadId===immediateId&&c.text.includes(immediate)),
        workerCreates:calls.filter(c=>c.cmd==="create_thread"&&c.botLink?.botId===bot).map(c=>c.botLink.requestId),
        workerCorrectModels:calls.filter(c=>c.cmd==="create_thread"&&c.botLink?.botId===bot).every(c=>c.model==="test/worker"),
        claims:calls.filter(c=>c.cmd==="claim_bot_input"&&c.threadId===workerId).map(c=>c.requestId),
        autoSafe:summaries.every(t=>!t.includes("synthetic-manual-fixture")&&!t.includes("synthetic-paired-fixture")&&!t.includes("synthetic-followup-fixture")&&!t.includes("synthetic-queued-fixture")&&!t.includes("literal-example-only")&&!t.includes("assistant-private-example")&&!t.includes("synthetic-denied-fixture")&&!t.includes("synthetic-immediate-fixture")),
        safeMemoryCount:summaries.length,workerId,queueId,immediateId,followId,
        taskCount:state().tasks.length,privateMemory:state().memory.some(m=>JSON.stringify(m).includes("synthetic-"))};
      return info;
    }finally{release.resolve();api.invoke=base;}
  });
  for(const k of ["accepted","paired","directWork","nativeMetadataSafe","first","queued","followUp","queuedDuringHold","manualExact","pairedExact","privateModelReplyRemoved","rawUserStored","rawPrivateWork","workerCorrectModels","autoSafe","lostSourceBlocked","newBrainNoPrivateHistory","labelsSafe"])assert.equal(result[k],true,k+":"+JSON.stringify(result));
  assert.equal(result.privateMemory,false);
  assert.deepEqual(result.workerCreates.sort(),[result.workerId,result.queueId,result.immediateId].sort());
  assert.deepEqual(result.claims,[result.followId]);
  assert.equal(result.taskCount,4);
  console.log("PASS actual manual/paired durable send; same worker and dependency queue; automatic memory isolation",process.env.BOT_STORE_FIXTURE?"compiled SQLite":"synthetic Map",JSON.stringify(result));
}finally{store.close();await browser?.close();await server.close();}
