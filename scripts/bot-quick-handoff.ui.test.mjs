// Real browser, application entry and ordinary work dispatcher. Only native
// IPC and its responses are simulated, never the Bot runtime/decision path.
import { existsSync } from "node:fs";
import assert from "node:assert/strict";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { testHostStore } from "./bot-store-fixture.mjs";
import { nativeFixture } from "./bot-entry-fixture.mjs";

const server=await createServer({logLevel:"error",server:{host:"127.0.0.1",port:5195,strictPort:false}});
const sqlite=testHostStore();
let browser;
try {
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH||(existsSync("/usr/bin/chromium")?"/usr/bin/chromium":undefined)});
  const page=await browser.newPage({viewport:{width:390,height:844}});
  await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
  await page.exposeFunction("nativeBotStore",sqlite.run);
  await page.addInitScript(nativeFixture);
  await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
  const result=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts");
    const api=window.__TAURI_INTERNALS__, base=api.invoke;
    const log=[], brains=new Map();
    api.invoke=async(cmd,a={})=>{
      if (cmd==="bot_drive_listing") {
        log.push(["probe",a.drive]);
        if(a.drive==="C") return {kind:"blocked",text:"目标机拒绝访问"};
        if(a.drive==="E") return {kind:"delegate"};
        if(a.drive==="F") { await new Promise(r=>window.unblock=r); return {kind:"delegate"}; }
        return {kind:"answer",text:"[目录] Documents\n[文件] test.txt"};
      }
      if(cmd==="create_thread" && a.botBrain) {
        const t={...await base(cmd,a), id:crypto.randomUUID(),botBrain:true,items:[]}; brains.set(t.id,t);log.push(["brain"]);return structuredClone(t);
      }
      if(cmd==="send_prompt" && brains.has(a.threadId)){
        const t=brains.get(a.threadId),n=t.items.length;
        const terminal=a.text.endsWith("检查等待审批")?"needs_confirmation":a.text.endsWith("检查模拟授权失败")?"error":a.text.includes("检查示例文件集合")?"bot_handoff":"end_turn";
        if(terminal==="error")t.items.push({id:n+1,type:"system",level:"error",text:"目标机拒绝访问"});
        else t.items.push({id:n+1,type:"assistant",text: terminal==="end_turn"?"你好，我们聊聊。":"这不是可以当作完成的结果"});
        t.items.push({id:n+2,type:"turn",stopReason:terminal});return;
      }
      if(cmd==="get_thread" && brains.has(a.threadId)) return structuredClone(brains.get(a.threadId));
      if(cmd==="create_thread" && a.botLink) log.push(["work",a.botLink.requestId]);
      return base(cmd,a);
    };
    const id=crypto.randomUUID();await rt.createBot("边界测试",id);
    await rt.saveBot({name:"边界测试",remember:false,profile:{cwd:"/synthetic",freshScratch:false,roam:null,quote:"",agentKind:"lyra",model:"test/worker",mode:"build",reasoningEffort:""}},id,rt.bots().find(b=>b.id===id).revision);
    const lines=()=>rt.bots().find(b=>b.id===id).lines;
    const last=()=>lines().at(-1).text;
    const send=(s,key=crypto.randomUUID(),images=[])=>rt.send(id,s,undefined,key,images);
    await send("查D盘目录");const fast={text:last(),operations:[...log]};
    const replay=crypto.randomUUID(); await send("查E盘目录",replay);const afterOverflow=log.filter(x=>x[0]==="work").length;
    const replayResult=await send("查E盘目录",replay);
    await send("查C盘目录");const denied=last();
    const pending=send("查F盘目录");while(!window.unblock)await new Promise(r=>setTimeout(r,5));await rt.stopBotTurn(id);window.unblock();await pending;
    const cancelled=last(),beforeChat=log.filter(x=>x[0]==="work").length;
    await send("你好");const chat=last();
    const image={mimeType:"text/plain",name:"fixture.txt",data:"Ym90"};
    await send("检查示例文件集合",crypto.randomUUID(),[image]);const work=log.filter(x=>x[0]==="work").at(-1)?.[1];
    const forwarded=window.calls.find(c=>c.cmd==="send_prompt" && c.threadId===work);
    await send("检查模拟授权失败"); const deniedNative=last(); await send("检查等待审批");const waiting=last();
    await send("帮我递归扫描整个目录");const finalCount=log.filter(x=>x[0]==="work").length;
    return {tail:lines().slice(-14).map(l=>l.text),fast,afterOverflow,replayResult,cancelled,denied,beforeChat,chat,forwarded,deniedNative,waiting,finalCount,log};
  });
  if(result.finalCount!==3) console.error(result);
  assert.deepEqual(result.fast.operations,[["probe","D"]]);assert.match(result.fast.text,/Documents/);
  assert.equal(result.afterOverflow,1);assert.equal(result.replayResult,false);
  assert.match(result.denied,/拒绝/);assert.match(result.cancelled,/已停止/);assert.equal(result.beforeChat,1);
  assert.match(result.chat,/我们聊聊/);assert.match(result.forwarded.text,/检查示例文件集合/);
  assert.match(result.waiting,/原会话确认/);assert.equal(result.forwarded.images[0].data,"Ym90");assert.match(result.deniedNative,/拒绝/);assert.equal(result.finalCount,3);
  console.log("PASS: actual app send entry • fast/overflow/replay/denial/cancel/chat/native handoff with attachment/explicit long task");
} finally {sqlite.close();await browser?.close();await server.close();}
