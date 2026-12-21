// Real Nova composer + paired Starlink host request handler. Only native
// storage, provider replies and the relay transport use deterministic fixtures.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";
const server=await createServer({logLevel:"error",server:{host:"127.0.0.1",port:5204,strictPort:false}});
const store=testHostStore();
let browser;
try {
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH||(existsSync("/usr/bin/chromium")?"/usr/bin/chromium":undefined)});
  const page=await browser.newPage({viewport:{width:1500,height:840}});
  await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
  await page.exposeFunction("nativeBotStore",store.run);
  await page.addInitScript(nativeFixture);
  await page.addInitScript(()=>{
    const api=window.__TAURI_INTERNALS__, base=api.invoke;
    api.invoke=async(cmd,a)=>{
      const result=await base(cmd,a);
      if(cmd==="get_settings") result.terminalMenuItems=[{id:"agy1",mode:"antigravity",name:"反重力 CLI",bypassPermissions:false}];
      return result;
    };
  });
  await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
  page.setDefaultTimeout(8000);
  await page.waitForFunction(async () => !!(await import("/src/store.ts")).state.settings);
  page.on("pageerror", e => console.error(e.message));
  const id = await page.evaluate(async () => {
    const api = window.__TAURI_INTERNALS__, base = api.invoke;
    const rt = await import("/src/bots/runtime.ts");
    const {refreshThreads} = await import("/src/store.ts");
    const brains = new Map();
    let hold = true;
    api.invoke = async (cmd,a={}) => {
      if (cmd === "create_thread" && a.botBrain) {
        const t = await base(cmd,a);
        brains.set(t.id,t);
        return structuredClone(t);
      }
      if (cmd === "get_thread" && brains.has(a.threadId)) return structuredClone(brains.get(a.threadId));
      if (cmd === "send_prompt" && brains.has(a.threadId)) {
        const t = brains.get(a.threadId);
        const input = a.text.split("【用户消息】\n").at(-1);
        const push = item => t.items.push({id:t.items.length+1,...item});
        const action = (kind, rawInput) => {
          push({type:"tool",kind,status:"completed",rawInput});
          push({type:"turn",stopReason:"bot_handoff"});
        };
        push({type:"user",text:a.text});
        if (input === "另开任务检查配色") {
          // The native turn finishes after the WebView's last observation.
          // Only the next renderer can see that completed handoff.
          t.running = true;
          const threads = JSON.parse(sessionStorage.getItem("mock-work"));
          const late = structuredClone(t);
          late.running = false;
          late.items.push({id:late.items.length+1,type:"tool",kind:"bot_dispatch",status:"completed",rawInput:{action:"start"}});
          late.items.push({id:late.items.length+1,type:"turn",stopReason:"bot_handoff"});
          sessionStorage.setItem("mock-work", JSON.stringify(threads.map(row=>row.id===late.id ? late : row)));
          window.savedTurn = true;
        } else if (input === "导出每周统计") {
          t.running = true;
          window.decide = () => {
            action("bot_ask",{question:"用哪种格式导出？",options:["CSV","JSON"]});
            t.running = false;
          };
        } else if (input === "查历史会话里的统计") {
          action("bot_history",{query:"统计"});
        } else if (input === "在吗") {
          push({type:"assistant",text:"我在。"});
          push({type:"turn",stopReason:"end_turn"});
        } else action("bot_dispatch",{action: input === "CSV" ? "start" : "continue"});
        return;
      }
      if (cmd === "create_thread" && a.botLink && hold) {
        hold = false;
        await new Promise(resolve => { window.releaseWork = resolve; });
      }
      if (cmd === "search_threads") {
        return [{threadId:"manual",hits:[{snippet:"每周统计表"}]}, ...[...brains.keys()].map(threadId=>({threadId,hits:[{snippet:"hidden prompt"}]}))];
      }
      if (cmd === "bot_work_status" && a.threadId === window.terminal) return {running:true,cursor:0,target:{agentKind:"lyra",model:""}};
      if (cmd === "create_terminal_thread") window.terminal = a.botLink?.requestId;
      return base(cmd,a);
    };
    await base("create_thread", {model:"test/manual",cwd:"/synthetic"});
    await refreshThreads();
    const id = crypto.randomUUID();
    await rt.createBot("工作助手",id);
    await rt.saveBot({name:"工作助手",remember:false},id,rt.bots().find(b=>b.id===id).revision);
    rt.select(id);
    window.botState = () => rt.bots().find(b=>b.id===id);
    return id;
  });
  const box = page.getByLabel("Bot 消息",{exact:true});
  const send = async text => { await box.fill(text); await box.press("Enter"); };
  const history = page.locator(".bot-history");
  const tracker = page.locator(".bot-tracker");
  await send("导出每周统计");
  await page.waitForFunction(()=>!!window.decide);
  await send("在吗");
  await page.waitForFunction(()=>window.botState().inbox?.[0]?.text==="在吗");
  assert.match(await tracker.innerText(), /等待处理/);
  await page.evaluate(()=>window.decide());
  await history.getByText("我在。",{exact:true}).waitFor();
  assert.equal(await page.evaluate(()=>window.botState().tasks.length),0);
  assert.match(await tracker.innerText(), /待你确认/);
  await history.getByRole("button",{name:"CSV",exact:true}).click();
  await history.getByRole("button",{name:"发送回答"}).click();
  await page.waitForFunction(()=>!!window.releaseWork);
  assert.equal(await box.isEnabled(),true);
  assert.match(await tracker.innerText(), /导出每周统计/);
  await send("查历史会话里的统计");
  await history.getByText("每周统计表",{exact:true}).waitFor();
  assert.doesNotMatch(await history.innerText(), /hidden prompt/);
  assert.equal(await page.evaluate(()=>window.botState().tasks.length),1);
  await page.evaluate(()=>window.releaseWork());
  await page.waitForFunction(()=>window.botState().tasks[0].phase==="done");
  const first = await page.evaluate(()=>window.botState().tasks[0]);
  const prompt = await page.evaluate(t=>window.calls.find(c=>c.cmd==="send_prompt" && c.threadId===t).text,first.id);
  for(const fragment of ["导出每周统计","用哪种格式导出","CSV"]) assert.ok(prompt.includes(fragment), fragment);
  const ref = {kind:"task",id:first.id,title:first.title};
  await page.evaluate(async({id,ref})=>{
    const rt=await import("/src/bots/runtime.ts");
    await rt.send(id,"为何没有创建任务",undefined,crypto.randomUUID(),[],ref);
  },{id,ref});
  assert.equal(await page.evaluate(()=>window.botState().tasks.length),1);
  await send("用反重力cli做，再查一下");
  await page.waitForFunction(()=>window.botState().tasks.length===2 && !!window.terminal);
  const second = await page.evaluate(()=>window.botState().tasks[1]);
  assert.equal(second.menuId,"agy1");
  assert.match(second.dispatchedText,/导出每周统计/);
  assert.notEqual(second.id,first.id);
  assert.equal(second.matter.id,first.matter.id);
  assert.equal(await page.evaluate(()=>window.calls.some(c=>c.cmd==="claim_bot_input")),false);
  await tracker.getByRole("button",{name:"全部事项"}).click();
  assert.equal(await tracker.locator(".bot-track-row").count(),1);
  await tracker.locator(".bot-track-row").click();
  if (process.env.BOT_SCREENSHOTS) await page.screenshot({path:"../bot-wide.png"});
  await page.setViewportSize({width:390,height:844});
  await page.locator(".bot-panel").getByRole("button",{name:/事项/}).first().click();
  await tracker.getByText("进度",{exact:true}).waitFor();
  assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));
  if (process.env.BOT_SCREENSHOTS) await page.screenshot({path:"../bot-mobile.png"});
  const request = await page.evaluate(async id=>{
    const rt = await import("/src/bots/runtime.ts");
    const key = crypto.randomUUID();
    await rt.send(id,"另开任务检查配色",undefined,key,[],undefined,()=>{});
    return key;
  },id);
  await page.waitForFunction(()=>window.savedTurn);
  await page.reload({waitUntil:"domcontentloaded"});
  await page.evaluate(async () => { window.reloaded = await import("/src/bots/runtime.ts"); });
  await page.waitForFunction(({id,request})=>{
    return window.reloaded.bots().find(b=>b.id===id)?.tasks.find(t=>t.request===request)?.phase==="done";
  },{id,request});
  const recovery = await page.evaluate(async id=>({
    tasks:window.reloaded.bots().find(b=>b.id===id).tasks,
    calls:window.calls.filter(c=>c.cmd==="send_prompt"),
  }),id);
  assert.equal(recovery.calls.length,1,"the model prompt is never replayed");
  assert.equal(recovery.calls[0].threadId,request);
  assert.equal(recovery.tasks.length,3);
  assert.equal(new Set(recovery.tasks.map(t=>t.matter.id)).size,2);
  console.log("PASS reload after handoff and before worker creation");
  console.log("PASS pending inbox, inline question, history isolation, delayed worker, fresh CLI session, grouped timeline");
} finally {store.close();await browser?.close();await server.close();}
