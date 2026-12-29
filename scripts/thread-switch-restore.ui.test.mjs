// Real StageRail -> openThread -> ChatView/HTML transcript. Only the native IPC is synthetic.
import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { chromium } from "playwright-core";
import { createServer } from "vite";
const html=`<!doctype html><meta charset=utf-8><style>html,body,#root{margin:0;height:100%}#root{display:flex}#chat{display:flex;flex:1;min-width:0}#rail{width:148px}</style><div id=root><div id=chat></div><div id=rail></div></div>
<script type=module>
const [{render},{createComponent},{ChatView},{StageRail},{initResponsiveLayout},store] = await Promise.all([
 import("@solidjs/web"),import("solid-js"),import("/src/components/ChatView.tsx"),import("/src/components/StageRail.tsx"),
 import("/src/responsive.ts"),import("/src/store.ts"),import("/src/app.css")]);
initResponsiveLayout();store.initTheme();window.store=store;
store.setState(s=>{s.threads=Object.values(window.db).map(({items,...t})=>t);s.running.a=true;});
render(()=>createComponent(ChatView,{}),document.querySelector("#chat"));
render(()=>createComponent(StageRail,{}),document.querySelector("#rail"));
await store.openThread("a",{viewOnly:true});window.ready=true;
</script>`;
const server=await createServer({logLevel:"error",server:{host:"127.0.0.1",port:5257,strictPort:false},
 plugins:[{name:"switch-restore-test",configureServer(s){s.middlewares.use(async(req,res,next)=>{
  if(req.url!=="/__switch_test")return next();res.setHeader("content-type","text/html");res.end(await s.transformIndexHtml(req.url,html));
 });}}]});
let browser;
try{
 await server.listen();
 browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH || process.env.TEST_BROWSER});
 const page=await browser.newPage({viewport:{width:1260,height:810}});
 page.setDefaultTimeout(25000);
 await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
 await page.addInitScript(()=>{
  const db=window.db={};
  for(const [id,title] of [["a","主会话"],["b","[指挥·规划与验证]"],["c","另一工作区"]]){
   const items=Array.from({length:id==="a"?180:6},(_,i)=>({type:["user","assistant","turn"][i%3],id:i+1,ts:i+1,
      text:title+" · "+(i+1)+" 正文内容 "+("这是可以读到的内容。".repeat((i%5)+1)),images:[],totalTokens:10}));
   db[id]={id,title,cwd:id==="c"?"/fixture/other":"/fixture/repo",subagent:id==="b",parentThreadId:id==="a"?null:"a",createdAt:id.charCodeAt(0),updatedAt:2000,
    agentKind:"lyra",model:"test/test",running:false,unreadTurns:0,items,historyRevision:"r1-"+id};
  }
  window.extendTail=()=>{
   const t=db.a;
   for(let i=t.items.length+1;i<=278;i++)t.items.push({type:"system",level:"task-wait",id:i,ts:i,text:""});
   t.items.push({type:"assistant",id:279,ts:279,text:"` ` `"},{type:"thought",id:280,ts:280,text:"Clean"});
  };
  db.a.items.push({type:"user",id:181,ts:181,text:"继续核对原会话的三个结果",images:[]},
   {type:"assistant",id:182,ts:182,text:"最新可见进展：结果已整理"});
  for(let i=183;i<=200;i++)db.a.items.push({type:"system",level:"task-wait",id:i,ts:i,text:""});
  const pg=(t,start,end)=>({items:structuredClone(t.items.slice(start,end)),historyRevision:t.historyRevision,
   historyBefore:start>0?{before:start,revision:t.historyRevision}:null,historyAfter:end<t.items.length?{before:end,revision:t.historyRevision}:null});
  let callback=0;window.calls=[];window.__TAURI_EVENT_PLUGIN_INTERNALS__={unregisterListener(){}};
  window.__TAURI_INTERNALS__={metadata:{currentWindow:{label:"main"},currentWebview:{label:"main"}},transformCallback:()=>++callback,unregisterCallback(){},convertFileSrc:x=>x,
   async invoke(cmd,a={}){
    window.calls.push([cmd,a]);const t=db[a.threadId];
    if(cmd==="get_thread_view"){
      const view={...t,...pg(t,Math.max(0,t.items.length-96),t.items.length)};
      if(window.hold===a.threadId){window.hold=null;await new Promise(r=>window.release=r);}return structuredClone(view);
    }
    if(cmd==="get_thread_history_page"){
      const n=a.before; const page=a.direction==="after"?pg(t,n,Math.min(t.items.length,n+96)):pg(t,Math.max(0,n-96),n);
      if(window.holdPage===a.threadId){window.holdPage=null;await new Promise(r=>window.releasePage=r);}return page;
    }
    if(cmd==="get_thread_history_at"){const at=t.items.findIndex(i=>i.id===a.itemId);if(at<0)return null;const start=Math.max(0,Math.min(t.items.length-96,at-48));return pg(t,start,Math.min(t.items.length,start+96));}
    if(cmd==="get_thread_items")return structuredClone(t.items.filter(i=>a.itemIds.includes(i.id)));
    if(cmd==="get_model_options")return {configOptions:[],modes:null};
    if(cmd==="directory_exists")return true;
    if(cmd==="scratch_dir")return "/fixture";
    if(cmd==="get_relay_status")return {enabled:false,connected:false};
    if(cmd==="plugin:event|listen")return ++callback;
    if(/^(list_|get_logs|get_relay_inbox|get_prompt_history|migrate_)/.test(cmd))return [];
    return null;
   }};
 });
 const check=async(name,f)=>{try{await f();console.log("PASS "+name);}catch(e){console.error("FAIL "+name+": "+e.message);process.exitCode=1;}};
 const settle=()=>page.evaluate(async()=>{for(let i=0;i<5;i++)await new Promise(requestAnimationFrame);});
 const wait=async(id)=>{await page.waitForFunction(id=>window.store.state.currentId===id&&!window.store.state.loadingThread,id);await settle();};
 const go=async(id)=>{await page.locator('#rail button[title="'+({a:"主会话",b:"[指挥·规划与验证]",c:"另一工作区"}[id])+'"]').click();await wait(id);};
 const list=page.locator(".html-transcript");
 const shot=async(name)=>{if(process.env.NOVA_SWITCH_ARTIFACTS){await mkdir(process.env.NOVA_SWITCH_ARTIFACTS,{recursive:true});await page.screenshot({path:process.env.NOVA_SWITCH_ARTIFACTS+"/"+name+".png"});}};
 const markers=()=>list.evaluate(el=>{const top=el.getBoundingClientRect().top, bottom=el.getBoundingClientRect().bottom;
    return [...el.querySelectorAll(".ht-user[data-item-id]")].map(n=>({id:Number(n.dataset.itemId),dy:n.getBoundingClientRect().top-top,abs:n.getBoundingClientRect().top})).filter(x=>x.abs>=top&&x.abs<bottom);});
 const calls=cmd=>page.evaluate(cmd=>window.calls.filter(x=>x[0]===cmd).length,cmd);
 await page.goto(new URL("/__switch_test",server.resolvedUrls.local[0]).href);await page.waitForFunction(()=>window.ready);await wait("a");
 assert.match(await list.innerText(),/继续核对原会话的三个结果/);
 await go("b");assert.match(await list.innerText(),/规划与验证/);
 await page.evaluate(()=>window.extendTail());
 await go("a");await shot("01-active-return");
 await check("running main after advisor: confirmed same-revision prefix plus fresh tail, no full history fetch",async()=>{
   assert.match(await list.innerText(),/继续核对原会话的三个结果/);
   const a=await page.evaluate(()=>window.store.state.items.map(x=>x.id));assert.equal(a.at(-1),280);assert.equal(new Set(a).size,a.length);
   assert.equal(await calls("get_thread"),0);assert.equal(await calls("get_thread_history_page"),0);
 });
 // Open a specific earlier page as a reader, not the tail. Its active anchor must survive a return on desktop.
 await page.evaluate(async()=>{await window.store.loadAdjacentThreadHistory("a");});
 await list.evaluate(el=>{el.scrollTop=Math.min(390,el.scrollHeight/3);el.dispatchEvent(new Event("scroll"));});await settle();
 const old=(await markers())[0];assert.ok(old,"visible ordinary turn before switch");
 await go("c");assert.match(await list.innerText(),/另一工作区/);await go("a");await shot("02-reader-return");
 await check("desktop keeps exact visible item and nearby offset, including across workspaces",async()=>{
   const next=(await markers()).find(x=>x.id===old.id);assert.ok(next,"lost reading item "+old.id);assert.ok(Math.abs(next.dy-old.dy)<5,JSON.stringify({old,next}));
 });
 await page.evaluate(()=>{window.hold="b";window.release=null;});
 await page.locator('#rail button[title="[指挥·规划与验证]"]').click();
 await page.waitForFunction(()=>window.release);
 // The old view request is deliberately blocked; fire the actual rail control while it is pending.
 await page.locator('#rail button[title="主会话"]').dispatchEvent("click");await wait("a");await page.evaluate(()=>window.release());await settle();
 await check("late advisor reply after A/B/A does not replace A",async()=>{assert.equal(await page.evaluate(()=>window.store.state.currentId),"a");assert.doesNotMatch(await list.innerText(),/规划与验证/);});
 // On a rewritten revision no cached prefix is trusted. The sparse bounded fill
 // must get the *real* earlier page, never substitute the previous revision.
 await go("b");
 await page.evaluate(()=>{const t=window.db.a;t.historyRevision="rewritten-a";
   t.items[180]={...t.items[180],text:"新版真实提问：独立复验"};
   t.items[181]={...t.items[181],text:"新版真实回复：已经复验"};
 });
 const n=await calls("get_thread_history_page");await go("a");
 await page.waitForFunction(()=>window.store.state.items.some(i=>i.text==="新版真实提问：独立复验"));await settle();
 await check("underfilled replaced tail gets real new-revision context, bounded unique reads",async()=>{
  const text=await list.innerText();assert.match(text,/新版真实提问/);assert.doesNotMatch(text,/继续核对原会话的三个结果/);
  assert.equal(await calls("get_thread_history_page")-n,1);
  assert.equal(await calls("get_thread"),0);
 });
 await page.evaluate(()=>{window.holdPage="a";window.releasePage=null;window.stale=window.store.loadAdjacentThreadHistory("a");});
 await page.waitForFunction(()=>window.releasePage);
 await go("c");await go("a");
 const first=await page.evaluate(()=>window.store.state.items[0].id);
 await page.evaluate(()=>window.releasePage());assert.equal(await page.evaluate(()=>window.stale),false);
 await check("late prior-page response is ignored after A/C/A",async()=>{assert.equal(await page.evaluate(()=>window.store.state.items[0].id),first);});
 // Open a true non-tail position, then let enough activity land while away to leave a gap.
 await list.evaluate(el=>{el.scrollTop=Math.min(160,el.scrollHeight/3);el.dispatchEvent(new Event("scroll"));});await settle();
 const reader=(await markers())[0];assert.ok(reader);
 await go("b");await page.evaluate(()=>{
   const t=window.db.a;for(let id=281;id<=520;id++)t.items.push({id,ts:id,text:"全新正文 "+id,type:["user","assistant","turn"][(id-281)%3],images:[]});
 });
 await go("a");await check("detached reader keeps separate window across a real gap, not fabricated adjacency",async()=>{
   const same=(await markers()).find(x=>x.id===reader.id);assert.ok(same);assert.ok(Math.abs(same.dy-reader.dy)<5);
   await page.getByRole("button",{name:"回到最新消息"}).click();await page.waitForFunction(()=>window.store.state.items.at(-1).id===520);await settle();
   assert.equal(await page.evaluate(()=>window.store.state.items.length),96);
   assert.match(await list.innerText(),/全新正文/);assert.doesNotMatch(await list.innerText(),/新版真实提问/);
 });
 // Pathological but valid: hundreds of status records. Never auto-scan all history.
 // A genuine manual earlier-page action can still reach the real older context.
 await go("b");await page.evaluate(()=>{
  const t=window.db.a;t.historyRevision="long-quiet";t.items=Array.from({length:400},(_,i)=>({type:"system",id:i+1,ts:i+1,level:"task-wait",text:""}));
  t.items[24]={type:"user",id:25,ts:25,text:"更早窗口的原始提问",images:[]};
  t.items[399]={type:"thought",id:400,ts:400,text:"Clean"};
 });
 const start=await calls("get_thread_history_page");await go("a");
 await page.waitForFunction(()=>window.store.state.items[0]?.id<=113);await settle();
 await check("very long process-only tail caps automatic work; manual earlier action remains usable",async()=>{
  assert.equal((await calls("get_thread_history_page"))-start,2);
  await page.getByRole("button",{name:"查看更早记录"}).click();await page.waitForFunction(()=>window.store.state.items.some(x=>x.id===25));await settle();
  assert.match(await list.innerText(),/更早窗口的原始提问/);assert.equal((await calls("get_thread_history_page"))-start,3);
 });
 // The host may truncate and write a different generation with the same numeric item IDs.
 // Matching IDs alone must never restore an offset or virtual row measurements in that generation.
 await go("b");await page.evaluate(()=>{
   window.replaceAnchorFixture=(revision,stamp,label)=>{
     const t=window.db.a;t.historyRevision=revision;t.items=Array.from({length:200},(_,i)=>({
       type:["user","assistant","turn"][i%3],id:i+1,ts:stamp+i,text:label+" "+(i+1),images:[],totalTokens:10,
     }));
   };window.replaceAnchorFixture("generation-first",5000,"原一代");
 });await go("a");
 const detach=async()=>{await list.evaluate(el=>{el.scrollTop=450;el.dispatchEvent(new Event("scroll"));});await settle();
   const first=(await markers())[0];assert.ok(first);return first.id;};
 const distanceFromBottom=()=>list.evaluate(el=>el.scrollHeight-el.clientHeight-el.scrollTop);
 const priorItem=await detach();await go("b");
 await page.evaluate(()=>window.replaceAnchorFixture("generation-replaced",9000,"新一代"));await go("a");
 await check("A/advisor/A: unrelated revision reusing reading ID drops the old anchor",async()=>{
   assert.ok(await page.evaluate(id=>window.store.state.items.some(i=>i.id===id),priorItem));
   assert.match(await list.innerText(),/新一代/);assert.ok(await distanceFromBottom()<3,"unrelated replacement stayed at prior reading offset");
 });
 await detach();await page.evaluate(async()=>{
   window.replaceAnchorFixture("generation-in-place",13000,"再次替换");
   await window.store.openThread("a",{refreshVisible:true});
 });await wait("a");
 await check("same visible thread: authoritative revision replacement discards old virtual position",async()=>{
   assert.match(await list.innerText(),/再次替换/);assert.ok(await distanceFromBottom()<3,"in-place replacement retained obsolete offset");
 });
} finally{await browser?.close();await server.close();}
