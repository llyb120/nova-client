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
      if(cmd==="bot_drive_listing") {
        log.push(["disk",a.drive]);
        return {kind:"answer",text:"[目录] Documents"};
      }
      if(cmd==="create_thread" && a.botBrain) {
        const t={...await base(cmd,a), id:crypto.randomUUID(),botBrain:true,items:[]}; brains.set(t.id,t);log.push(["brain"]);return structuredClone(t);
      }
      if(cmd==="send_prompt" && brains.has(a.threadId)){
        const t=brains.get(a.threadId);
        const n=t.items.push({id:t.items.length+1,type:"user",text:a.text});
        log.push(["model",a.text.slice(a.text.lastIndexOf("【用户消息】"))]);
        const request=a.text.slice(a.text.lastIndexOf("【用户消息】")).split("\n").at(-1);
        const deny=request==="检查模拟授权失败";
        const terminal=request==="检查等待审批"?"needs_confirmation":deny?"error":
          /一级目录|太大的文档|检查示例文件集合|检查无法及时完成|递归扫描|查询但不要委派/.test(request)?"bot_handoff":
          /第3行|文件大小|仓库分支|输出原文/.test(request)?"bot_quick_answer":"end_turn";
        if(request==="检查无法及时完成") await new Promise(r=>window.unblock=r);
        const quick=request.includes("第3行")?"READY=true":request.includes("文件大小")?"52 字节":request.includes("仓库分支")?"develop":"{\"action\":\"start\",\"title\":\"不得派单\"}";
        if(deny)t.items.push({id:n+1,type:"system",level:"error",text:"目标机拒绝访问"});
        else if(terminal==="bot_handoff") t.items.push({id:n+1,type:"tool",kind:"bot_dispatch",status:"completed",rawInput:request.includes("一级目录") ? {action:"start",title:"列出一级目录",delivery:"answer"} : {action:"start",title:"检查文档内容",step_title:"读取文档"}});
        else t.items.push({id:n+1,type:"assistant",text:terminal==="bot_quick_answer"?quick:terminal==="end_turn"?"你好，我们聊聊。":"这不是可以当作完成的结果"});
        t.items.push({id:n+2,type:"turn",stopReason:terminal});return;
      }
      if(cmd==="get_thread" && brains.has(a.threadId)) return structuredClone(brains.get(a.threadId));
      if(cmd==="create_thread" && a.botLink) log.push(["work",a.botLink.requestId]);
      return base(cmd,a);
    };
    const id=await rt.prepareBotCreate();await rt.createBot("边界测试",id);
    await rt.saveBot({name:"边界测试",remember:false,profile:{cwd:"/synthetic",freshScratch:false,roam:null,quote:"",agentKind:"lyra",model:"test/worker",mode:"build",reasoningEffort:""}},id,rt.bots().find(b=>b.id===id).revision);
    const lines=()=>rt.bots().find(b=>b.id===id).lines;
    const last=()=>lines().at(-1).text;
    const send=(s,key=crypto.randomUUID(),images=[])=>rt.send(id,s,undefined,key,images);
    await send("把 notes.md 第3行给我");const read=last();
    await send("文件大小是多少");const info=last();
    await send("当前仓库分支是哪个");const git=last();
    await send("读取输出原文");const literal=last();
    const fastWork=log.filter(x=>x[0]==="work").length;
    // A fresh directory listing is real work. The restricted Bot can
    // only hand it off for a read-only answer, never probe the disk itself.
    await send("看看 D 盘的一级目录");
    const diskId=log.filter(x=>x[0]==="work").at(-1)?.[1];
    const disk=window.calls.find(c=>c.cmd==="send_prompt" && c.threadId===diskId)?.text;
    const replay=crypto.randomUUID();await send("读取一个太大的文档",replay);
    const afterOverflow=log.filter(x=>x[0]==="work").length;
    const replayResult=await send("读取一个太大的文档",replay);
    const pending=send("检查无法及时完成");
    while(!window.unblock)await new Promise(r=>setTimeout(r,5));
    await send("算了你先停止吧");
    window.unblock();await pending;
    const cancelled=last();
    await send("你好");const chat=last();
    const blocked=log.filter(x=>x[0]==="work").length;
    const image={mimeType:"text/plain",name:"fixture.txt",data:"Ym90"};
    await send("检查示例文件集合",crypto.randomUUID(),[image]);
    const work=log.filter(x=>x[0]==="work").at(-1)?.[1];
    const forwarded=window.calls.find(c=>c.cmd==="send_prompt" && c.threadId===work);
    await send("检查模拟授权失败");const denied=last();
    await send("检查等待审批");const waiting=last();
    await send("查询但不要委派");const noHandoff=last();
    await send("帮我递归扫描整个目录");const finalCount=log.filter(x=>x[0]==="work").length;
    return {read,info,git,literal,disk,fastWork,afterOverflow,replayResult,cancelled,chat,blocked,forwarded,denied,waiting,noHandoff,finalCount,log};
  });
  if(result.finalCount!==4)console.error(result);
  assert.equal(result.read,"READY=true");assert.equal(result.info,"52 字节");assert.equal(result.git,"develop");
  assert.match(result.literal,/不得派单/);assert.match(result.disk,/D 盘的一级目录/);assert.match(result.disk,/仅做只读调查/);assert.equal(result.fastWork,0);
  assert.deepEqual(result.log.filter(x=>x[0]==="disk"),[]);
  assert.equal(result.afterOverflow,2);assert.equal(result.replayResult,false);
  assert.match(result.cancelled,/已停止/);assert.match(result.chat,/我们聊聊/);assert.equal(result.blocked,2);
  assert.match(result.forwarded.text,/检查示例文件集合/);assert.equal(result.forwarded.images[0].data,"Ym90");
  assert.match(result.denied,/拒绝/);assert.match(result.waiting,/原会话确认/);assert.match(result.noHandoff,/没另开/);assert.equal(result.finalCount,4);
  console.log("PASS: app entry • read/file metadata/Git HEAD/no action injection/limit and replay/cancellation/chat/attachment/denial/approval/explicit handoff refusal");
} finally {sqlite.close();await browser?.close();await server.close();}
