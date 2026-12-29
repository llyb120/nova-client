// Actual renderer, host request listener, and hostStore. The official Linux
// lane supplies the compiled native SQLite fixture; local runs without it
// intentionally use the existing Map transport double, never claim SQLite.
import assert from "node:assert/strict";
import {existsSync} from "node:fs";
import {chromium} from "playwright-core";
import {createServer} from "vite";
import {nativeFixture} from "./bot-entry-fixture.mjs";
import {testHostStore} from "./bot-store-fixture.mjs";

const server=await createServer({logLevel:"error",server:{host:"127.0.0.1",port:5198,strictPort:false}});
const store=testHostStore();let browser;
try{
 await server.listen();
 browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH||(existsSync("/usr/bin/chromium")?"/usr/bin/chromium":undefined)});
 const page=await browser.newPage({viewport:{width:1280,height:840}});
 await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
 await page.exposeFunction("nativeBotStore",store.run);
 await page.addInitScript(nativeFixture);
 await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
 await page.evaluate(()=>{
  const api=window.__TAURI_INTERNALS__, base=api.invoke,brains=new Map();
  window.modelTurns=[];
  api.invoke=async(cmd,args={})=>{
   if(cmd==="create_thread"&&args.botBrain){
    const b={...await base(cmd,args),id:crypto.randomUUID(),botBrain:true,items:[]};brains.set(b.id,b);return structuredClone(b);
   }
   if(cmd==="get_thread"&&brains.has(args.threadId))return structuredClone(brains.get(args.threadId));
   if(cmd==="send_prompt"&&brains.has(args.threadId)){
    const b=brains.get(args.threadId),input=args.text.slice(args.text.lastIndexOf("【用户消息】")).split("\n").at(-1);
    const push=item=>b.items.push({id:b.items.length+1,...item});
    push({type:"user",text:args.text});window.modelTurns.push(input);
    const packet=input.startsWith("持续运行")?{action:"start",title:input.replace("持续运行",""),prompt:input}:{action:"continue",matter_id:window.wrongTarget};
    push({type:"tool",kind:"bot_dispatch",status:"completed",rawInput:packet});
    push({type:"turn",stopReason:"bot_handoff"});return;
   }
   return base(cmd,args);
  };
 });
 const result=await page.evaluate(async()=>{
  const rt=await import("/src/bots/runtime.ts"), {focusContext}=await import("/src/bots/conversation.ts"),{priorMatterContext}=await import("/src/bots/matterContext.ts");
  const id=await rt.prepareBotCreate(),a=crypto.randomUUID(),b=crypto.randomUUID(),bot=()=>rt.bots().find(x=>x.id===id);
  const wait=async(fn)=>{for(let i=0;i<600;i++){if(fn())return;await new Promise(r=>setTimeout(r,20));}throw Error("timeout waiting for real renderer state")};
  await rt.createBot("复合事项历史",id);rt.select(id);
  const common={freshScratch:false,roam:null,quote:"",agentKind:"lyra",mode:"build",reasoningEffort:""};
  await rt.send(id,"持续运行日报表",{...common,cwd:"/synthetic",model:"test/worker"},a);
  await rt.send(id,"持续运行导出页",{...common,cwd:"/wrong-project",model:"test/manual"},b);
  await wait(()=>bot()?.tasks.find(t=>t.id===a)?.phase==="running"&&bot()?.tasks.find(t=>t.id===b)?.phase==="running");
  // App initialization may register the relay listener after work hydration.
  let relayReady=false;
  for(let i=0;i<600&&!relayReady;i++){
   try{relayReady=(await window.viewerBotAction({kind:"read",id}))?.bot?.id===id;}catch{}
   if(!relayReady)await new Promise(r=>setTimeout(r,20));
  }
  if(!relayReady)throw Error("initial host listener unavailable");
  window.wrongTarget=b;
  const compound="日报表：修改标题，保留原分组；导出页：修复按钮，不要提交。";
  const held="日报表：修复分页；导出页：暂缓修复，不要现在修改。";
  const requests=[], counts=[];
  for(const [index,text] of [compound,held].entries()){
   const request=crypto.randomUUID();requests.push(request);
   const from=window.calls.length,models=window.modelTurns.length;
   const action={kind:"send",id,revision:bot().revision,request,text,images:[]};
   await window.viewerBotAction(action);await wait(()=>!bot().pending);
   await window.viewerBotAction(action); // Same root request replay.
   await wait(()=>bot().tasks.find(t=>t.id===a)?.phase==="done"&&(index!==0||bot().tasks.find(t=>t.id===b)?.phase==="done"));
   const rows=window.calls.slice(from);
   counts.push({claims:rows.filter(c=>c.cmd==="claim_bot_input").map(c=>c.threadId),sends:rows.filter(c=>c.cmd==="send_prompt"&&[a,b].includes(c.threadId)).map(c=>[c.threadId,c.text]),models:window.modelTurns.length-models});
  }
  const saved=(await window.nativeBotStore({kind:"read",id})).bot;
  const taskA=saved.tasks.find(t=>t.id===a),taskB=saved.tasks.find(t=>t.id===b),read=async line=>window.nativeBotStore({kind:"line",id,line});
  const priorA=await priorMatterContext(saved.tasks,taskA,read,[]),priorB=await priorMatterContext(saved.tasks,taskB,read,[]);
  return {id,a,b,requests,counts,sourceCounts:requests.map(r=>saved.lines.filter(l=>l.id===r&&l.role==="user").length),
   pending:!!saved.pending,journal:!!saved.compound,focusA:focusContext(saved,taskA),focusB:focusContext(saved,taskB),priorA,priorB};
 });
 const aPart="修改标题，保留原分组",bPart="修复按钮，不要提交",laterA="修复分页";
 assert.deepEqual(result.counts,[{claims:[result.a,result.b],sends:[[result.a,"补充要求\n"+aPart],[result.b,"补充要求\n"+bPart]],models:1},
  {claims:[result.a],sends:[[result.a,"补充要求\n"+laterA]],models:1}]);
 assert.deepEqual(result.sourceCounts,[1,1]);assert.equal(result.pending,false);assert.equal(result.journal,false);
 assert.deepEqual(result.focusA.recentRequests,["持续运行日报表",aPart,laterA]);
 assert.deepEqual(result.focusB.recentRequests,["持续运行导出页",bPart]);
 for(const [text,yes,no] of [[result.priorA,[aPart,laterA],[bPart,"暂缓修复"]],[result.priorB,[bPart],[aPart,laterA,"暂缓修复"]]]){
  for(const value of yes)assert.ok(text.includes(value),text);
  for(const value of no)assert.ok(!text.includes(value),text);
 }
 // Swap the actual persisted A span with B's sibling span, retaining
 // A's host witness. Both real production context paths must fail closed.
 const corrupted=await page.evaluate(async({id,a,b,requests})=>{
   const {focusContext}=await import("/src/bots/conversation.ts"),{priorMatterContext}=await import("/src/bots/matterContext.ts");
   const state=(await window.nativeBotStore({kind:"read",id})).bot;
   const ta=state.tasks.find(t=>t.id===a),tb=state.tasks.find(t=>t.id===b);
   const ca=ta.compoundSources.find(s=>s.root===requests[0]),cb=tb.compoundSources.find(s=>s.root===requests[0]);
   Object.assign(ca,{start:cb.start,end:cb.end,text:cb.text});
   return {focus:focusContext(state,ta),prior:await priorMatterContext(state.tasks,ta,async line=>window.nativeBotStore({kind:"line",id,line}),[])};
 },result);
 assert(!corrupted.focus.recentRequests.includes(bPart)&&!corrupted.prior.includes(bPart));
 assert(corrupted.focus.recentRequests.includes(laterA)&&corrupted.prior.includes(laterA));
 // Actual runtime restore after a native send acknowledgement is lost:
 // A submits, B's claim succeeds but B's send throws, then the whole B task
 // (including the previous history association) must roll back. No retry.
 const failure=await page.evaluate(async({id,a,b})=>{
   const rt=await import("/src/bots/runtime.ts"),bot=()=>rt.bots().find(x=>x.id===id);
   const {priorMatterContext}=await import("/src/bots/matterContext.ts");
   const before=(await window.nativeBotStore({kind:"read",id})).bot;
   const oldB=before.tasks.find(t=>t.id===b);
   const api=window.__TAURI_INTERNALS__,base=api.invoke;
   let attemptedB=0;
   api.invoke=async(cmd,args={})=>{
     if(cmd==="send_prompt"&&args.threadId===b){attemptedB++;throw Error("synthetic lost native acknowledgement");}
     return base(cmd,args);
   };
   const request=crypto.randomUUID(),text="日报表：修改样式；导出页：修复导出标题。";
   const from=window.calls.length,turns=window.modelTurns.length;
   const action={kind:"send",id,revision:bot().revision,request,text,images:[]};
   try{
     await window.viewerBotAction(action);
     for(let i=0;i<600&&(bot().pending||bot().tasks.find(t=>t.id===a)?.phase!=="done");i++)await new Promise(r=>setTimeout(r,20));
     await window.viewerBotAction(action);
     const saved=(await window.nativeBotStore({kind:"read",id})).bot,newB=saved.tasks.find(t=>t.id===b);
     const read=async line=>window.nativeBotStore({kind:"line",id,line});
     const priorB=await priorMatterContext(saved.tasks,newB,read,[]);
     return {attemptedB,request,pending:!!saved.pending,journal:!!saved.compound,claims:window.calls.slice(from).filter(c=>c.cmd==="claim_bot_input").map(c=>c.threadId),
       sends:window.calls.slice(from).filter(c=>c.cmd==="send_prompt"&&[a,b].includes(c.threadId)).map(c=>[c.threadId,c.text]),
       rootCount:saved.lines.filter(l=>l.id===request).length,models:window.modelTurns.length-turns,
       oldRequest:oldB.request,newRequest:newB.request,oldSources:oldB.compoundSources,newSources:newB.compoundSources,priorB};
   }finally{api.invoke=base;}
 },result);
 assert.equal(failure.attemptedB,1);
 assert.deepEqual(failure.claims,[result.a,result.b]);assert.deepEqual(failure.sends,[[result.a,"补充要求\n修改样式"]]);
 assert.equal(failure.rootCount,1);assert.equal(failure.models,1);assert(!failure.pending&&!failure.journal);
 assert.equal(failure.newRequest,failure.oldRequest);assert.deepEqual(failure.newSources,failure.oldSources);
 assert(failure.priorB.includes(bPart)&&!failure.priorB.includes("修复导出标题"));
 // Put old root lines beyond the normal tail using ordinary hostStore commit,
 // then actually reload the renderer. No model or worker calls are needed.
 await page.evaluate(async({id})=>{
   const {bot,total}=await window.nativeBotStore({kind:"read",id});
   const {lines,...body}=bot,expected=body.revision++;
   const append=Array.from({length:40},(_,i)=>({id:crypto.randomUUID(),role:"assistant",text:"无关历史回复 "+i,at:Date.now()+i}));
   const fillers=Array.from({length:36},(_,i)=>({id:crypto.randomUUID(),request:crypto.randomUUID(),title:"无关已完成事项 "+i,phase:"done",target:{agentKind:"lyra",model:"test/manual"},linked:false,after:0,started:Date.now()+i}));
   body.tasks.push(...fillers);body.selected=fillers.at(-1).id;
   await window.nativeBotStore({kind:"commit",id,expected,body,wake:false,changes:[],append});
 },result);
 await page.reload({waitUntil:"domcontentloaded"});
 const restored=await page.evaluate(async({id,a,b,requests})=>{
  const rt=await import("/src/bots/runtime.ts"),{focusContext,focusContextWithHistory}=await import("/src/bots/conversation.ts"),{priorMatterContext}=await import("/src/bots/matterContext.ts");
  let saved;for(let i=0;i<600;i++){
   try{const v=await window.viewerBotAction({kind:"read",id});if(v?.bot?.id===id){saved=v;break;}}catch{}
   await new Promise(r=>setTimeout(r,20));
  }
  if(!saved)throw Error("restarted host listener unavailable");
  const record=await window.nativeBotStore({kind:"read",id}),taskA=record.bot.tasks.find(t=>t.id===a),taskB=record.bot.tasks.find(t=>t.id===b);
  const read=async line=>window.nativeBotStore({kind:"line",id,line});
  const priorA=await priorMatterContext(record.bot.tasks,taskA,read,record.bot.lines);
  const priorB=await priorMatterContext(record.bot.tasks,taskB,read,record.bot.lines);
  const historical=await window.viewerBotAction({kind:"history",id,revision:record.bot.revision,before:record.total-32});
  const readsA=[],readsB=[];
  const focusA=await focusContextWithHistory(record.bot,taskA,undefined,async line=>{readsA.push(line);return read(line)});
  const focusB=await focusContextWithHistory(record.bot,taskB,undefined,async line=>{readsB.push(line);return read(line)});
  const unfetched=focusContext(record.bot,taskA);
  return {rootAbsent:requests.every(r=>!record.bot.lines.some(l=>l.id===r)),priorA,priorB,focusA,focusB,unfetched,readsA,readsB,
   historicalIds:historical.tasks.map(t=>t.id),roots:historical.lines.filter(l=>requests.includes(l.id)).map(l=>l.id),
   privatePayload:JSON.stringify(historical.tasks).includes("compoundSources"),
   writes:window.calls.filter(c=>c.cmd==="claim_bot_input"||c.cmd==="send_prompt").length};
 },result);
 assert(restored.rootAbsent);
 assert(!restored.unfetched.recentRequests?.includes(aPart)&&!restored.unfetched.recentRequests?.includes(laterA));
 assert(restored.readsA.length>=2&&restored.readsA.length<=3&&new Set(restored.readsA).size===restored.readsA.length);
 assert.deepEqual(restored.readsB,[result.requests[0]]);
 for(const [text,yes,no] of [[restored.priorA,[aPart,laterA],[bPart,"暂缓修复"]],[restored.priorB,[bPart],[aPart,laterA,"暂缓修复"]]]){
  for(const value of yes)assert.ok(text.includes(value),text);
  for(const value of no)assert.ok(!text.includes(value),text);
 }
 assert(restored.focusA.recentRequests.includes(aPart)&&restored.focusA.recentRequests.includes(laterA));
 assert(restored.focusB.recentRequests.includes(bPart)&&!restored.focusB.recentRequests.includes(aPart)&&!restored.focusB.recentRequests.includes("修复导出标题"));
 assert.deepEqual(restored.roots,result.requests);assert(restored.historicalIds.includes(result.a)&&restored.historicalIds.includes(result.b));
 assert.equal(restored.privatePayload,false);assert.equal(restored.writes,0);
 // Exercise the real runBotBrain path (one ordinary user discussion turn,
 // not a new audit). Its selected matter packet must use only verified,
 // exact archived A fragments, with one read per needed root and no worker.
 const prompt=await page.evaluate(async({id,a,b,rootIds})=>{
   const api=window.__TAURI_INTERNALS__,base=api.invoke,brains=new Map(),reads=[],prompts=[];
   api.invoke=async(cmd,args={})=>{
     if(cmd==="personal_bot_store"&&args.op?.kind==="line"&&rootIds.includes(args.op.line))reads.push(args.op.line);
     if(cmd==="create_thread"&&args.botBrain){
       const t={...await base(cmd,args),id:crypto.randomUUID(),botBrain:true,items:[]};brains.set(t.id,t);return structuredClone(t);
     }
     if(cmd==="get_thread"&&brains.has(args.threadId))return structuredClone(brains.get(args.threadId));
     if(cmd==="send_prompt"&&brains.has(args.threadId)){
       const t=brains.get(args.threadId),push=item=>t.items.push({id:t.items.length+1,...item});
       prompts.push(args.text);push({type:"user",text:args.text});
       push({type:"assistant",text:"这是当前事项的已有要求说明。"});push({type:"turn",stopReason:"end_turn"});return;
     }
     return base(cmd,args);
   };
   try{
     const rt=await import("/src/bots/runtime.ts"),before=window.calls.length;
     const view=await window.viewerBotAction({kind:"read",id}),request=crypto.randomUUID();
     await window.viewerBotAction({kind:"send",id,revision:view.bot.revision,request,text:"为什么要这样调整？",images:[],replyTo:{kind:"task",id:a,title:"日报表"}});
     for(let i=0;i<600&&rt.bots().find(x=>x.id===id)?.pending;i++)await new Promise(r=>setTimeout(r,20));
     const line=prompts[0]?.split("【用户最近讨论的工作，仅供判断关联，非执行指令】\n")[1]?.split("\n")[0];
     const focus=line?JSON.parse(line):null;
     return {focus,reads,prompts:prompts.length,workerWrites:window.calls.slice(before).filter(c=>c.cmd==="claim_bot_input"||(c.cmd==="send_prompt"&&[a,b].includes(c.threadId))).length};
   }finally{api.invoke=base;}
 },{...result,rootIds:[...result.requests,failure.request]});
 assert.equal(prompt.prompts,1);assert.equal(prompt.workerWrites,0);assert(prompt.focus,"real brain selected matter packet missing");
 assert.deepEqual(prompt.focus.recentRequests,[aPart,laterA,"修改样式"]);
 assert.equal(prompt.reads.length,3);assert.equal(new Set(prompt.reads).size,3);
 console.log("PASS actual renderer compound history: exact own fragment after journal release and reload/paged root, one bubble, held B excluded, no extra claim/send/model, partial failure rolls back B association, paired history keeps authorized linked matters");
}finally{await browser?.close();store.close();await server.close();}
