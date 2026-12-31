// Real Nova Composer + ChatView at desktop/mobile width. Native IPC is
// synthetic here; the Rust tests separately exercise real process events.
import assert from "node:assert/strict";
import { chromium } from "playwright-core";
import { createServer } from "vite";
const html=`<!doctype html><meta charset=utf-8><style>html,body,#root{margin:0;height:100%}#root{display:flex;min-width:0}</style><div id=root></div>
<script type=module>
const [{render},{createComponent},{ChatView},responsive,store] = await Promise.all([
 import("@solidjs/web"),import("solid-js"),import("/src/components/ChatView.tsx"),
 import("/src/responsive.ts"),import("/src/store.ts"),import("/src/app.css")]);
responsive.initResponsiveLayout();store.initTheme();window.store=store;
store.setState(s=>{s.threads=Object.values(window.db).map(({items,...t})=>t);s.running.a=true;});
render(()=>createComponent(ChatView,{}),document.querySelector("#root"));
await store.openThread("a",{viewOnly:true});window.ready=true;
window.update=(level,text)=>store.setState(s=>{
 const row={type:"system",id:4,ts:Date.now(),level,text};
 const at=s.items.findIndex(x=>x.id===4);if(at<0)s.items.push(row);else s.items[at]=row;
});
</script>`;
const server=await createServer({logLevel:"error",cacheDir:"tmp/bashpoll-ui-vite",server:{host:"127.0.0.1",port:0},
 plugins:[{name:"background-card-fixture",configureServer(s){s.middlewares.use(async(req,res,next)=>{
  if(req.url!=="/__background_test")return next();res.setHeader("content-type","text/html");res.end(await s.transformIndexHtml(req.url,html));
 });}}]});
let browser;
try{
 await server.listen();
 browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH||process.env.TEST_BROWSER,chromiumSandbox:true});
 for(const width of [1280,390]){
 const page=await browser.newPage({viewport:{width,height:840}});
 page.setDefaultTimeout(60000);
 await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
 await page.addInitScript(()=>{
  const launch=(id,job,title)=>({type:"tool",id,ts:Date.now(),toolCallId:"fixture-"+job,title,kind:"execute",status:"completed",
     content:[{type:"content",content:{type:"text",text:"命令转后台"}}],locations:[],rawOutput:{jobId:job}});
  window.db={a:{id:"a",title:"等待命令",cwd:"/fixture/repo",createdAt:1,updatedAt:2,agentKind:"lyra",model:"test/test",running:true,unreadTurns:0,
   items:[{type:"user",id:1,ts:1,text:"执行测试",images:[]},launch(2,7,"cargo test"),launch(3,9,"npm test")],historyRevision:"r1"},
   b:{id:"b",title:"另一会话",cwd:"/fixture/other",createdAt:2,updatedAt:3,agentKind:"lyra",model:"test/test",running:false,unreadTurns:0,items:[],historyRevision:"r2"}};
  let callback=0;window.calls=[];window.__TAURI_EVENT_PLUGIN_INTERNALS__={unregisterListener(){}};
  window.__TAURI_INTERNALS__={metadata:{currentWindow:{label:"main"},currentWebview:{label:"main"}},transformCallback:()=>++callback,unregisterCallback(){},convertFileSrc:x=>x,
   async invoke(cmd,a={}){
    window.calls.push([cmd,a]);const t=window.db[a.threadId];
    if(cmd==="get_thread_view")return structuredClone({...t,historyBefore:null,historyAfter:null});
    if(cmd==="get_thread_items")return structuredClone(t.items.filter(i=>a.itemIds.includes(i.id)));
    if(cmd==="get_model_options")return {configOptions:[],modes:null};
    if(cmd==="directory_exists")return true;
    if(cmd==="scratch_dir")return "/fixture";
    if(cmd==="get_relay_status")return {enabled:false,connected:false};
    if(cmd==="plugin:event|listen")return ++callback;
    if(cmd==="watch_background_task")return new Promise(resolve=>{(window.watchers??={})[a.jobId]=resolve;});
    if(cmd==="cancel_background_task")return "cancelled";
    if(/^(list_|get_logs|get_relay_inbox|get_prompt_history|migrate_)/.test(cmd))return [];
    return null;
   }};
 });
 await page.goto(new URL("/__background_test",server.resolvedUrls.local[0]).href);
 await page.waitForFunction(()=>window.ready);
 const rows=page.locator(".background-tasks-row.running");
 await rows.nth(1).waitFor();
 assert.equal(await rows.count(),2);
 await page.evaluate(()=>window.update("background-progress","等待后台任务 7 结束…\ncompiling A\n后台任务 9 已结束"));
 const progress=page.locator(".background-tasks-progress");
 await progress.waitFor();
 assert.match(await progress.innerText(),/compiling A/);
 assert.equal(await rows.count(),2,"stdout cannot mark a sibling done");
 const row=rows.filter({hasText:"cargo test"});
 assert.match(await row.innerText(),/compiling A/);
 assert.equal(await progress.evaluate(el=>el.clientWidth<=el.parentElement.clientWidth&&el.getBoundingClientRect().right<=innerWidth),true);
 await page.evaluate(()=>window.update("background-progress","等待后台任务 7 结束…\nlinking B"));
 await page.waitForFunction(()=>document.querySelector(".background-tasks-progress")?.textContent?.includes("linking B"));
 assert.equal(await progress.count(),1,"the same host item updates, not another row");
 await page.waitForFunction(()=>!!window.watchers?.[7]&&!!window.watchers?.[9]);
 await page.evaluate(()=>window.watchers[7]("timedOut"));
 await page.waitForFunction(()=>document.querySelectorAll(".background-tasks-row.running").length===1);
 assert.match(await rows.innerText(),/npm test/);
 assert.equal(await progress.count(),0);
 await page.evaluate(()=>window.update("background","后台任务 7 已结束"));
 await rows.getByRole("button",{name:"停止后台任务 9"}).click();
 assert.equal(await page.evaluate(()=>window.calls.filter(([cmd])=>cmd==="cancel_background_task").length),1);
 assert.deepEqual(await page.evaluate(()=>window.calls.find(([cmd])=>cmd==="cancel_background_task")[1]),{threadId:"a",jobId:9});
 await page.waitForFunction(()=>document.querySelector(".background-tasks-count")?.textContent==="全部已结束");
 await page.locator(".background-tasks-toggle").click();
 const panel=await page.locator(".background-tasks").innerText();
 assert.match(panel,/已超时 · #7/);
 assert.match(panel,/已停止 · #9/);
 assert.equal(await rows.count(),0);
 console.log("PASS real background task panel",width,"progress, sibling isolation, exact stop");
 await page.close();
 }
}finally{await browser?.close();await server.close();}
