// Real StageRail -> openThread -> ChatView/HTML transcript. Only the native IPC is synthetic.
import assert from "node:assert/strict";
import { mkdir, readFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { chromium } from "playwright-core";
import { createServer } from "vite";
const html=`<!doctype html><meta charset=utf-8><style>html,body,#root{margin:0;height:100%}#root{display:flex}#chat{display:flex;flex:1;min-width:0}#rail{width:148px}</style><div id=root><div id=chat></div><div id=rail></div></div>
<script type=module>
const [{render},{createComponent},{ChatView},{StageRail},{initResponsiveLayout},store] = await Promise.all([
 import("@solidjs/web"),import("solid-js"),import("/src/components/ChatView.tsx"),import("/src/components/StageRail.tsx"),
 import("/src/responsive.ts"),import("/src/store.ts"),import("/src/app.css")]);
initResponsiveLayout();store.initTheme();window.store=store;await store.initStore();
store.setState(s=>{s.threads=Object.values(window.db).map(({items,...t})=>t);s.running.a=true;});
render(()=>createComponent(ChatView,{}),document.querySelector("#chat"));
render(()=>createComponent(StageRail,{}),document.querySelector("#rail"));
await store.openThread("a",{viewOnly:true});window.ready=true;
</script>`;
const server=await createServer({cacheDir:join(tmpdir(),"nova-advisor-identity-vite-"+process.pid),logLevel:"error",server:{host:"127.0.0.1",port:5257,strictPort:false},
 plugins:[{name:"switch-restore-test",configureServer(s){s.middlewares.use(async(req,res,next)=>{
  if(req.url!=="/__switch_test")return next();res.setHeader("content-type","text/html");res.end(await s.transformIndexHtml(req.url,html));
 });}}]});
let browser;
try{
 await server.listen();
 browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH || process.env.TEST_BROWSER});
 const page=await browser.newPage({viewport:{width:1260,height:810}});
 page.setDefaultTimeout(25000);page.on("pageerror",e=>console.log("pageerror",e.message));
 await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
 const nativeFixture=process.env.NOVA_ADVISOR_NATIVE_FIXTURE ? JSON.parse(await readFile(process.env.NOVA_ADVISOR_NATIVE_FIXTURE,"utf8")) : null;
 await page.addInitScript(nativeFixture=>{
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
  const confirmed=nativeFixture || {"body":[{"id":2,"text":"先前草稿，不应进卡片。","ts":1,"type":"assistant"},{"content":[],"id":3,"kind":"other","locations":[],"status":"completed","title":"read source","toolCallId":"native","ts":1,"type":"tool"},{"id":4,"text":"{\"acceptance\":[\"相同输入返回一致。\",\"保留原行为。\"],\"plan\":\"只改入口的一条规则。\\n不需要重复查文件。\"}","ts":1,"type":"assistant"}],"turn":{"advisorReply":{"itemIds":[4],"role":"planner","sourceSha256":"3a30978e7f84eb52aa1cfc413bfbe004212948f64777616aba3832e10e013f4f"},"durationMs":1,"id":5,"stopReason":"end_turn","ts":1,"type":"turn"},"user":{"id":1,"text":"只读规划：核对 src/main.rs。","ts":1,"type":"user"}};
  if(!nativeFixture){
   confirmed.turn.turnInstanceId="exact-native-occurrence";
   confirmed.turn.advisorReply.turnInstanceId=confirmed.turn.turnInstanceId;
  }
  window.accepted=confirmed.turn;
  db.b.items=[confirmed.user,...confirmed.body,{...confirmed.turn,advisorReply:undefined}];
  const callbacks=new Map(),listeners=new Map();
  window.emitAcp=(threadId,ops)=>{const handler=listeners.get("acp:update");if(!handler)throw Error("real ACP listener not registered");
    handler({event:"acp:update",id:10,payload:{threadId,ops}});};
  let callback=0;window.calls=[];window.__TAURI_EVENT_PLUGIN_INTERNALS__={unregisterListener(){}};
  window.__TAURI_INTERNALS__={metadata:{currentWindow:{label:"main"},currentWebview:{label:"main"}},transformCallback:fn=>{callbacks.set(++callback,fn);return callback;},unregisterCallback(){},convertFileSrc:x=>x,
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
    if(cmd==="plugin:event|listen"){listeners.set(a.event,callbacks.get(a.handler));return ++callback;}
    if(cmd==="list_threads")return Object.values(db).map(({items,...t})=>t);
    if(cmd==="get_settings")return {
  theme: "ink-dark",
  relayServer: "http://127.0.0.1:0",
  relayToken: "mobile-test-token",
  relayName: "office-pc",
  starlinkHostEnabled: true,
  starlinkServer: "",
  simpleMode: false,
  headlessBrowserEnabled: false,
  knowledgeGraphEnabled: false,
  lyraEnabled: true,
  lyraScheduler: "ctf",
  antigravityEnabled: false,
  modelFavorites: [],
  sceneModels: {
    lightweight: [{ agentKind: "lyra", model: "demo/model-a" }],
    coding: [{ agentKind: "lyra", model: "demo/model-a" }],
    computer: [{ agentKind: "lyra", model: "demo/model-a" }],
  },
  sessionShortcuts: [],
  terminalMenuItems: [],
  terminalFontSize: 13,
  lyraProviders: [],
};

    if(/^(list_|get_logs|get_relay_inbox|get_prompt_history|migrate_)/.test(cmd))return [];
    return null;
   }};
 },nativeFixture);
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
 await page.evaluate(()=>{window.hold="b";window.release=null;});
 await page.locator('#rail button[title="[指挥·规划与验证]"]').click();
 await page.waitForFunction(()=>window.release);
 await page.evaluate(()=>window.emitAcp("b",[
   {t:"upsert",presentationOnly:true,item:window.accepted},
   {t:"upsert",presentationOnly:true,item:{...window.accepted,id:997}}
 ]));
 await page.evaluate(()=>window.release());await wait("b");
 const card=list.locator(".ht-advisor-reply");
 await card.waitFor();assert.equal(await card.count(),1);
 const ids=await page.evaluate(()=>window.store.state.items.map(i=>i.id));assert.equal(ids.includes(997),false);
 await page.evaluate(()=>{window.db.b.items[window.db.b.items.length-1]=window.accepted;window.emitAcp("b",[{t:"usage",usage:{inputTokens:21,outputTokens:2}},
  {t:"upsert",presentationOnly:true,item:window.accepted}]);});
 assert.equal(await page.evaluate(()=>window.store.state.liveUsage?.inputTokens),21);
 await go("a");assert.equal(await card.count(),0);
 const idCount=await page.evaluate(()=>window.store.state.items.length);
 await page.evaluate(()=>window.emitAcp("b",[{t:"upsert",presentationOnly:true,item:{...window.accepted,id:998}}]));
 assert.equal(await page.evaluate(()=>window.store.state.items.length),idCount);
 await go("b");await card.waitFor();assert.equal(await card.count(),1);
 await go("a");assert.match(await list.innerText(),/继续核对原会话的三个结果/);assert.equal(await card.count(),0);
 console.log("PASS native accepted advisor fixture -> real ACP event before pending snapshot -> correct planner card; absent marker ignored, next usage preserved; repeated right-rail switches no cross-thread card.");

 // The host allows edit-and-resend on a completed thread. `truncate_thread`
 // truncates at a chosen user row; `next_item_id` is max+1. Simulate the
 // authoritative host snapshot after a replacement generation with reused IDs
 // and identical raw JSON (ordinary user requested it as plain JSON).
 await page.evaluate(()=>{
   const b=window.db.b; b.historyRevision="post-edit-revision-b";
   const old=window.accepted;
   b.items=b.items.map(row=>({...row,ts:row.ts+9000,...(row.type==="turn"?{advisorReply:undefined,turnInstanceId:"replacement-native-occurrence"}:{}),...(row.type==="user"?{text:"普通用户的新请求：按原样输出这个 JSON，不是规划器"}:{})}));
   window.rewritten=structuredClone(b.items);
   window.hold="b";window.release=null;
 });
 await page.locator('#rail button[title="[指挥·规划与验证]"]').click();
 await page.waitForFunction(()=>window.release);
 // Late single-hop native event for the former generation, while new snapshot pending.
 await page.evaluate(()=>window.emitAcp("b",[{t:"upsert",presentationOnly:true,item:window.accepted}]));
 await page.evaluate(()=>window.release());await wait("b");
 assert.match(await list.innerText(),/普通用户的新请求/);
 const rew=await page.evaluate(()=>({current:window.store.state.currentId,history:window.store.state.history,tail:window.store.state.items.at(-1),old:window.accepted}));
 console.log("REWRITTEN_PENDING",JSON.stringify({current:rew.current,revision:rew.history?.revision,currentTs:rew.tail.ts,oldTs:rew.old.ts,marked:!!rew.tail.advisorReply,cardCount:await card.count()}));
 assert.equal(await card.count(),0,"late old accepted event must not mark ordinary same-JSON replacement generation");
 assert.equal(!!rew.tail.advisorReply,false,"old marker may not attach to reused ID in different generation");
 // Compare live late event once the new snapshot is already installed as well.
 await page.evaluate(()=>window.emitAcp("b",[{t:"upsert",presentationOnly:true,item:window.accepted}]));await settle();
 assert.equal(await card.count(),0,"stale presentation cannot mark already-loaded replacement turn");
 console.log("PASS replacement generation keeps ordinary identical JSON; delayed old marker never attaches");
 // Same timestamps are not identity. A new terminal UUID distinguishes even this.
 await go("a");
 await page.evaluate(()=>{
   const b=window.db.b;
   b.items=b.items.map(row=>({...row,ts:row.ts-9000}));
   window.hold="b";window.release=null;
   const current=b.items.at(-1);
   window.newAccepted={...current,advisorReply:{...window.accepted.advisorReply,turnInstanceId:current.turnInstanceId}};
 });
 await page.locator('#rail button[title="[指挥·规划与验证]"]').click();
 await page.waitForFunction(()=>window.release);
 await page.evaluate(()=>window.emitAcp("b",[
   {t:"upsert",presentationOnly:true,item:window.newAccepted},
   {t:"upsert",presentationOnly:true,item:window.accepted},
 ]));
 await page.evaluate(()=>window.release());await wait("b");
 assert.equal(await card.count(),1,"late stale generation cannot displace valid same-id event");
 assert.equal(await page.evaluate(()=>window.store.state.items.at(-1).advisorReply.turnInstanceId),"replacement-native-occurrence");
 console.log("PASS equal id/ts distinct generation, valid queued marker survives later stale marker.");

} finally{await browser?.close();await server.close();}
