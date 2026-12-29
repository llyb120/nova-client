// Actual renderer startup/reconciliation with deterministic IPC observations.
// The native Runtime SQLite case is tested separately in personal_bot.rs.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { existsSync } from "node:fs";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { newBot, line, workInput } from "../src/bots/conversation.ts";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";
const server=await createServer({root:process.env.NOVA_RECEIPT_APP_ROOT||process.cwd(),logLevel:"error",server:{host:"127.0.0.1",port:5198,strictPort:false}});
const store=testHostStore();
const id=await store.run({kind:"prepareCreate",scope:"local"}), now=Date.now(), target={agentKind:"lyra",model:"test/worker"};
const bot=newBot({name:"交付回执核验",remember:false,profile:{...target,cwd:"/synthetic",mode:"build"}},id);
const build=(title,binding,expected)=>{
  const request=randomUUID(), task={id:request,request,title,phase:"running",linked:true,after:0,started:now-20000,target,
    ...(expected?{dispatchedText:expected}:{}),...(binding?{dependencyResult:"old stale answer"}:{})};
  bot.tasks.push(task);line(bot,"user","raw user request "+title,undefined,request);
  return task;
};
const missing=build("旧记录", "missing"), ambiguous=build("重复输入", "ambiguous", "same input"), modern=build("正常记录", undefined,"modern exact input");
const live=build("运行中未确认", "missing");
const cli=build("旧CLI",undefined);cli.terminal="antigravity";
const legacy=build("旧独立执行器",undefined);legacy.target={...target,agentKind:"antigravity"};
const addDep=(title,parents)=>{
  const dep={id:randomUUID(),title,phase:"queued",linked:false,after:0,started:now,target,dependsOn:parents};
  dep.request=dep.id;dep.queuedSpec={input:"不应派发",action:"start",model:target.model,cwd:"/synthetic",profile:{...target,cwd:"/synthetic",mode:"build"}};
  bot.tasks.push(dep);return dep;
};
const dep=addDep("依赖未确认原始报告",[missing.id,ambiguous.id]),liveDep=addDep("等待仍运行的会话",[live.id]);
const cliPrompt=workInput("raw user request 旧CLI");
const threads=[missing,ambiguous,modern,live,cli,legacy].map(t=>({id:t.id,owner:id,requests:[t.request],personalWork:true,agentKind:t.target.agentKind,model:target.model,cwd:"/synthetic",title:t.title,createdAt:now,updatedAt:now,running:t===live,unreadTurns:0,
  ...(t===cli?{terminalThread:true,terminalConfig:{mode:"antigravity"}}:{}),
  items:[{id:1,type:"user",text:t.dispatchedText||"unrelated manual work",ts:now},{id:2,type:"assistant",text:t===modern?"结果：现代确切报告。":t===legacy?"结果：旧独立执行器回报。":"结果：UNRELATED PRIVATE SUCCESS",ts:now},{id:3,type:"turn",stopReason:"end_turn",ts:now,durationMs:25}]}));
bot.revision=1;const {lines,...body}=bot;
await store.run({kind:"commit",id,expected:null,scope:"local",body,wake:true,changes:[],append:lines});
let browser;
try{
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH||(existsSync("/usr/bin/chromium")?"/usr/bin/chromium":undefined)});
  const page=await browser.newPage({viewport:{width:1280,height:840}});
  page.setDefaultNavigationTimeout(120000);
  await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
  await page.exposeFunction("nativeBotStore",store.run);
  // Keep the initial transcript and native mock setup ordered, even on reload.
  await page.addInitScript({content:`localStorage.setItem("nova.bot.openIds",${JSON.stringify(JSON.stringify([id]))});localStorage.setItem("nova.bot.lastUsedId",${JSON.stringify(id)});sessionStorage.setItem("mock-work",${JSON.stringify(JSON.stringify(threads))});(${nativeFixture.toString()})();window.receiptReads=[];window.liveRunning=true;window.cliReads=0;{
    const base=window.__TAURI_INTERNALS__.invoke;
    window.__TAURI_INTERNALS__.invoke=async (cmd,a={})=>{
      if(a.threadId===${JSON.stringify(cli.id)}){
        if(cmd==="get_agy_terminal_turns"){window.cliReads++;return [{prompt:${JSON.stringify(cliPrompt)},model:"test/worker",response:"结果：旧CLI原会话正常回报。"}];}
        if(cmd==="get_terminal_cli_state")return {phase:"idle"};
        if(cmd==="bot_work_status"){window.receiptReads.push(structuredClone(a));return {cursor:0,running:false,target:{agentKind:"lyra",model:"test/worker"},terminal:"antigravity",report:null};}
      }
      const result=await base(cmd,a);
      if(cmd==="bot_work_status"&&a.botId===${JSON.stringify(id)}){
        window.receiptReads.push(structuredClone(a));
        if(a.threadId===${JSON.stringify(ambiguous.id)}&&result) return {...result,report:null,inputBinding:"ambiguous"};
        if(a.threadId===${JSON.stringify(live.id)}&&result)return {...result,running:window.liveRunning,inputBinding:"missing"};
      }
      return result;
    };
  }`});
  await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
  const waitStored=async (predicate,label,timeout=25000)=>{
    const end=Date.now()+timeout;
    let snapshot;
    while(Date.now()<end){
      snapshot=(await store.run({kind:"read",id})).bot;
      if(predicate(snapshot)) return snapshot;
      await new Promise(r=>setTimeout(r,50));
    }
    throw Error(label+": "+JSON.stringify(snapshot?.tasks.map(t=>[t.title,t.phase,t.unconfirmedInput])));
  };
  const recorded=await waitStored(b=>b.tasks.find(t=>t.id===missing.id).phase!=="running"&&b.tasks.find(t=>t.id===modern.id).phase==="done","idle/modern settlement");
  const actual={tasks:recorded.tasks,lines:recorded.lines,...await page.evaluate(()=>({reads:window.receiptReads,calls:window.calls}))};
  const a=actual.tasks.find(t=>t.id===missing.id), m=actual.tasks.find(t=>t.id===modern.id);
  console.log("settled states",actual.tasks.map(t=>[t.title,t.phase,t.after,t.unconfirmedInput]),actual.reads.map(r=>[r.threadId,r.expected,r.requestId]));
  assert.equal(a.phase,"interrupted","missing exact durable input must not settle the unrelated native turn");
  assert.equal(a.after,0);assert.equal(a.unconfirmedInput,"missing");
  assert.equal(m.after,3);assert.equal(m.phase,"done");
  const liveState=await waitStored(b=>b.tasks.find(t=>t.id===ambiguous.id).phase==="interrupted"&&
    b.tasks.find(t=>t.id===dep.id).phase==="cancelled"&&b.tasks.find(t=>t.id===live.id).unconfirmedInput==="missing","live diagnostic");
  assert.equal(liveState.tasks.find(t=>t.id===live.id).phase,"running","actual live uncertain work must not become interrupted");
  assert.equal(liveState.tasks.find(t=>t.id===live.id).after,0);
  assert.equal(liveState.tasks.find(t=>t.id===liveDep.id).phase,"queued","dependent must not launch while still running");
  assert.equal(liveState.tasks.find(t=>t.id===live.id).lastReceipt,undefined);
  const oldExecutors=await waitStored(b=>["done","interrupted","failed"].includes(b.tasks.find(t=>t.id===cli.id).phase)&&
    ["done","interrupted","failed"].includes(b.tasks.find(t=>t.id===legacy.id).phase),"legacy independent transcripts");
  assert.equal(oldExecutors.tasks.find(t=>t.id===cli.id).phase,"done");
  assert.equal(oldExecutors.tasks.find(t=>t.id===legacy.id).phase,"done");
  assert.ok(await page.evaluate(()=>window.cliReads>0),"CLI uses actual positional transcript projection");
  const legacyReads=await page.evaluate(()=>window.receiptReads);
  assert.equal(legacyReads.find(r=>r.threadId===cli.id).expected,cliPrompt);
  assert.equal(legacyReads.find(r=>r.threadId===cli.id).exactExpected,undefined);
  assert.equal(legacyReads.find(r=>r.threadId===legacy.id).expected,workInput("raw user request 旧独立执行器"));
  await page.evaluate(()=>{window.liveRunning=false;});
  const final=await waitStored(b=>b.tasks.find(t=>t.id===live.id).phase==="interrupted"&&
    b.tasks.find(t=>t.id===liveDep.id).phase==="cancelled","actual live work stopped");
  assert.equal(final.tasks.find(t=>t.id===ambiguous.id).after,0);
  assert.equal(final.tasks.find(t=>t.id===ambiguous.id).unconfirmedInput,"ambiguous");
  assert.equal(final.tasks.find(t=>t.id===dep.id).phase,"cancelled");
  assert.equal(final.tasks.find(t=>t.id===live.id).phase,"interrupted");
  assert.equal(final.tasks.find(t=>t.id===live.id).after,0);
  assert.equal(final.tasks.find(t=>t.id===liveDep.id).phase,"cancelled");
  assert.doesNotMatch(JSON.stringify(final),/UNRELATED PRIVATE SUCCESS|old stale answer/);
  assert.match(JSON.stringify(final.lines),/现代确切报告/);
  const read=actual.reads.find(r=>r.threadId===missing.id);
  assert.equal(read.expected,undefined);assert.equal(read.requestId,missing.request);
  assert.equal(actual.reads.find(r=>r.threadId===modern.id).expected,modern.dispatchedText);
  assert.equal(actual.reads.find(r=>r.threadId===modern.id).exactExpected,modern.dispatchedText);
  assert.equal(actual.reads.find(r=>r.threadId===modern.id).requestId,modern.request);
  const forbidden=()=>page.evaluate(()=>window.calls.filter(c=>["send_prompt","create_thread","personal_bot_chat","personal_bot_summarize","claim_bot_input","cancel_turn"].includes(c.cmd)));
  assert.deepEqual(await forbidden(),[]);
  const count=final.lines.length;
  await page.reload({waitUntil:"domcontentloaded"});
  await page.waitForFunction(async id=>(await import("/src/bots/runtime.ts")).bots().find(b=>b.id===id)?.tasks.find(t=>t.title==="正常记录")?.phase==="done",id);
  const reopened=(await store.run({kind:"read",id})).bot;
  assert.equal(reopened.lines.length,count);assert.equal(reopened.tasks.find(t=>t.id===missing.id).after,0);
  assert.deepEqual(await forbidden(),[]);
  console.log("PASS actual startup/reconcile: absent input and ambiguous native binding cannot settle unrelated work or launch dependencies, exact modern and legacy CLI/non-Lyra results preserved; actual live uncertain work stays running and its dependency waits, then settles unknown only after idle; reload intact; zero model/prompt/cancel calls.");
}finally{store.close();await browser?.close();await server.close();}
