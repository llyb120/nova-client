// Renderer loss during a real, stored Bot work reservation. Reuse the
// existing native SQLite fixture when compiled, otherwise label synthetic store.
import assert from "node:assert/strict";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";

const server=await createServer({logLevel:"error",server:{host:"127.0.0.1",port:5196,strictPort:false}});
const store=testHostStore();
let browser;
try {
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH,headless:true});
  async function open(seed){
    const page=await browser.newPage({viewport:{width:1280,height:840}});
    await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
    await page.exposeFunction("nativeBotStore",store.run);
    if(seed)await page.addInitScript(data=>sessionStorage.setItem("mock-work",data),seed);
    await page.addInitScript(nativeFixture);
    await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
    return page;
  }
  const oldPage=await open();
  const seed=await oldPage.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),bot=await rt.prepareBotCreate(),firstId=crypto.randomUUID(),nextId=crypto.randomUUID();
    await rt.createBot("启动时失去原渲染器",bot);
    const state=()=>rt.bots().find(b=>b.id===bot);
    await rt.saveBot({name:"启动时失去原渲染器",remember:false,profile:{cwd:"/synthetic",freshScratch:false,roam:null,quote:"",agentKind:"lyra",model:"test/worker",mode:"build",reasoningEffort:""}},bot,state().revision);
    const api=window.__TAURI_INTERNALS__,base=api.invoke,brains=new Map(),opening=Promise.withResolvers();
    api.invoke=async(cmd,a={})=>{
      if(cmd==="create_thread"&&a.botBrain){
        const t={...await base(cmd,a),botBrain:true,items:[],running:false};brains.set(t.id,t);return structuredClone(t);
      }
      if(cmd==="get_thread"&&brains.has(a.threadId))return structuredClone(brains.get(a.threadId));
      if(cmd==="send_prompt"&&brains.has(a.threadId)){
        const t=brains.get(a.threadId);
        const input=a.text.slice(a.text.lastIndexOf("【用户消息】")).split("\n").at(-1);
        if(input!=="持续运行索引检查")throw Error("unexpected initial input");
        for(const item of [{type:"user",text:a.text},{type:"tool",kind:"bot_dispatch",status:"completed",rawInput:{action:"start",title:"索引检查",prompt:input}},{type:"turn",stopReason:"bot_handoff"}])t.items.push({id:t.items.length+1,...item});
        return;
      }
      if(cmd==="create_thread"&&a.botLink?.requestId===firstId){
        opening.resolve();return new Promise(()=>{}); // renderer is lost before the native create is accepted
      }
      return base(cmd,a);
    };
    void rt.send(bot,"持续运行索引检查",undefined,firstId).catch(()=>{});
    await Promise.race([opening.promise,new Promise((_,fail)=>setTimeout(()=>fail(Error("real reservation did not open")),6000))]);
    const persisted=await window.nativeBotStore({kind:"read",id:bot});
    const task=persisted?.bot?.tasks?.find(t=>t.id===firstId);
    return {bot,firstId,nextId,phase:task?.phase,linked:task?.linked,nativeThreads:sessionStorage.getItem("mock-work")||"[]",brains:[...brains]};
  });
  assert.equal(seed.phase,"starting");assert.equal(seed.linked,false);
  // Close the original renderer while the native creation is outstanding.
  await oldPage.close();
  const restored=await open(seed.nativeThreads);
  const result=await restored.evaluate(async seed=>{
    const rt=await import("/src/bots/runtime.ts");
    const state=()=>rt.bots().find(b=>b.id===seed.bot);
    const until=async(fn,label,ms=6000)=>{const end=performance.now()+ms;do{const v=fn();if(v)return v;await new Promise(r=>setTimeout(r,10));}while(performance.now()<end);throw Error(label);};
    await until(()=>state()?.tasks.some(t=>t.id===seed.firstId),"stored Bot reservation did not restore");
    const before=state().tasks.find(t=>t.id===seed.firstId);
    const api=window.__TAURI_INTERNALS__,base=api.invoke,brains=new Map(seed.brains),proposals=[];
    api.invoke=async(cmd,a={})=>{
      if(cmd==="create_thread"&&a.botBrain){const t={...await base(cmd,a),botBrain:true,items:[],running:false};brains.set(t.id,t);return structuredClone(t);}
      if(cmd==="get_thread"&&brains.has(a.threadId))return structuredClone(brains.get(a.threadId));
      if(cmd==="send_prompt"&&brains.has(a.threadId)){
        const t=brains.get(a.threadId),input=a.text.slice(a.text.lastIndexOf("【用户消息】")).split("\n").at(-1);proposals.push(input);
        if(input!=="继续")throw Error("unexpected resumed input");
        for(const item of [{type:"user",text:a.text},{type:"tool",kind:"bot_dispatch",status:"completed",rawInput:{action:"continue",matter_id:seed.firstId,prompt:"继续"}},{type:"turn",stopReason:"bot_handoff"}])t.items.push({id:t.items.length+1,...item});
        return;
      }
      return base(cmd,a);
    };
    try{
      const ok=await rt.send(seed.bot,"继续",undefined,seed.nextId);
      await until(()=>state().lines.some(l=>l.id===seed.nextId)&&!state().pending,"restored follow-up did not settle");
      return {ok,before:{phase:before.phase,linked:before.linked},proposals,tasks:state().tasks.map(t=>({id:t.id,request:t.request,phase:t.phase,linked:t.linked})),
        lines:state().lines.map(l=>({id:l.id,role:l.role,text:l.text})),
        calls:window.calls.filter(c=>c.botLink?.botId===seed.bot||[seed.firstId,seed.nextId].includes(c.threadId)).map(c=>({cmd:c.cmd,botLink:c.botLink,threadId:c.threadId}))};
    }finally{api.invoke=base;}
  },seed);
  console.log(JSON.stringify({storage:process.env.BOT_STORE_FIXTURE?"compiled native SQLite":"synthetic Map",firstId:seed.firstId,nextId:seed.nextId,...result},null,2));
  assert.deepEqual(result.before,{phase:"starting",linked:false},"restored request must remain within startup observation window");
  assert.deepEqual(result.proposals,["继续"]);
  assert.equal(result.tasks.length,1,"unknown restored reservation must not be replaced");
  assert.equal(result.tasks[0].id,seed.firstId);
  assert.equal(result.calls.filter(c=>c.cmd==="create_thread"||c.cmd==="cancel_turn"||c.cmd==="send_prompt"||c.cmd==="claim_bot_input").length,0);
  assert.ok(result.lines.some(l=>l.role==="assistant"&&/未确认可接收补充.*未另建工作会话/.test(l.text)));
  console.log("PASS resumed unlinked reservation remained unconfirmed without new work or native steering");
} finally {store.close();await browser?.close();await server.close();}
