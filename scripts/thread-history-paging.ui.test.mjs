// Real ChatView+store in Chromium with the production SQLite crate over a test-only stdio bridge.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { chromium } from "playwright-core";
import { createServer } from "vite";
if (!process.env.NOVA_HISTORY_FIXTURE) throw Error("Build the synthetic native fixture and set NOVA_HISTORY_FIXTURE");
const root = `<!doctype html><meta charset=utf-8>
<style>html,body,#root{height:100%;margin:0} #root{display:flex}</style><div id=root></div>
<script type="module">
 const [{render},{createComponent},{ChatView},{initResponsiveLayout},store] = await Promise.all([
 import("@solidjs/web"),import("solid-js"),import("/src/components/ChatView.tsx"),
 import("/src/responsive.ts"),import("/src/store.ts"),import("/src/app.css")]);
 initResponsiveLayout();store.initTheme();window.store=store;
 render(()=>createComponent(ChatView,{}),document.querySelector("#root"));
</script>`;
const server=await createServer({logLevel:"error",server:{host:"127.0.0.1",port:5194,strictPort:false},
  plugins:[{name:"history-browser-test",configureServer(s){
    s.middlewares.use(async(req,res,next)=>{
      if(req.url!=="/__history_test")return next();
      res.setHeader("content-type","text/html");res.end(await s.transformIndexHtml(req.url,root));
    });
  }}]});
const native=spawn(process.env.NOVA_HISTORY_FIXTURE,[],{stdio:["pipe","pipe","inherit"]});
const waiting=[];
const fail=error=>{for(const w of waiting.splice(0))w.reject(error);};
native.on("error",fail);native.on("exit",code=>fail(Error("fixture exited: "+code)));
createInterface({input:native.stdout}).on("line",line=>{
  const result=JSON.parse(line), w=waiting.shift();
  if(result.error)w.reject(Error(result.error));else w.resolve(result.ok);
});
let browser;
try {
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH});
  const page=await browser.newPage({viewport:{width:1200,height:800}});
  await page.route("**/*",route=>new URL(route.request().url()).hostname==="127.0.0.1"?route.continue():route.abort());
  await page.exposeFunction("mockIPC",call=>new Promise((resolve,reject)=>{
    waiting.push({resolve,reject});native.stdin.write(JSON.stringify(call)+"\n");
  }));
  await page.addInitScript(()=>{
    window.calls=[];
    window.viewsDone={};
    let callback=0;
    window.__TAURI_EVENT_PLUGIN_INTERNALS__={unregisterListener(){}};
    window.__TAURI_INTERNALS__={metadata:{currentWindow:{label:"main"},currentWebview:{label:"main"}},
      transformCallback:()=>++callback,unregisterCallback(){},convertFileSrc:path=>path,
      async invoke(cmd,args={}){
        window.calls.push([cmd,args]);
        if(cmd.startsWith("get_thread")) {
          if(cmd==="get_thread_history_page") {
            if(window.holdPage) await new Promise(resolve=>{window.releasePage=resolve;});
            if(window.failPage){window.failPage=false;throw Error("test failure");}
          }
          const result=await window.mockIPC({cmd,args});
          if(cmd==="get_thread_view")window.viewsDone[args.threadId]=(window.viewsDone[args.threadId]||0)+1;
          return result;
        }
        if(cmd==="get_model_options")return {configOptions:[],modes:null};
        if(cmd==="directory_exists")return true;
        if(cmd==="scratch_dir")return "/test";
        if(cmd==="get_relay_status")return {enabled:false,connected:false};
        if(cmd==="plugin:event|listen")return ++callback;
        if(/^(list_|get_logs|get_relay_inbox|get_prompt_history|migrate_)/.test(cmd))return [];
        return null;
      }};
  });
  await page.goto(new URL("/__history_test",server.resolvedUrls.local[0]).href);
  await page.waitForFunction(()=>window.store);
  await page.evaluate(()=>window.store.openThread("history-a",{viewOnly:true}));
  const inspect=()=>page.evaluate(()=>{const s=window.store.state;return [s.currentId,s.items.length,s.items[0]?.id,s.items.at(-1)?.id];});
  const counts=()=>page.evaluate(()=>["get_thread_history_at","get_thread_history_page","get_thread"].map(cmd=>window.calls.filter(c=>c[0]===cmd).length));
  assert.deepEqual(await inspect(),["history-a",96,625,720]);assert.deepEqual(await counts(),[0,0,0]);
  assert.deepEqual(await page.evaluate(async()=>{
    const {state,ensureHistoryItems}=window.store;
    const before=state.items.find(it=>it.id===629);
    const out=[before.deferred,before.content.length];await ensureHistoryItems([629]);
    return [...out,state.items.find(it=>it.id===629).content[0].text];
  }),[true,0,"从数据库延迟读取"]);
  const list=page.locator(".html-transcript");
  await page.waitForFunction(()=>document.querySelector(".html-transcript-row"));
  await page.evaluate(()=>{window.failPage=true;});
  await list.evaluate(el=>{el.scrollTop=0;el.dispatchEvent(new Event("scroll"));});
  const retry=page.getByRole("button",{name:"较早记录加载失败 · 重试"});
  await retry.waitFor();
  const stable=page.locator(".html-transcript-row").filter({hasText:/记录 625，/}).first();
  const offset=async()=>(await stable.boundingBox()).y-(await list.boundingBox()).y;
  const original=await offset();await retry.click();
  await page.waitForFunction(()=>window.store.state.items[0]?.id===529);
  await page.waitForFunction(()=>{
    const transcript=document.querySelector(".html-transcript");
    const stable=[...transcript.querySelectorAll(".html-transcript-row")].find(el=>el.textContent.includes("记录 625，"));
    return stable && Math.abs(stable.getBoundingClientRect().top-transcript.getBoundingClientRect().top)<40;
  });
  assert.ok(Math.abs(await offset()-original)<=3);
  await page.evaluate(async()=>{
    await window.mockIPC({cmd:"append"});
    await window.store.openThread("history-a",{viewOnly:true,refreshVisible:true});
  });
  assert.deepEqual(await inspect(),["history-a",193,529,721]);
  await page.evaluate(()=>{window.holdPage=true;window.pending=window.store.loadAdjacentThreadHistory("history-a");});
  await page.waitForFunction(()=>window.releasePage);
  await page.evaluate(async()=>{
    await window.store.openThread("history-b",{viewOnly:true});window.holdPage=false;window.releasePage();
    await window.pending;
  });
  assert.deepEqual(await inspect(),["history-b",6,1,6]);
  await page.evaluate(()=>window.store.openThread("history-a",{viewOnly:true}));
  const before=await counts();
  await page.evaluate(()=>window.store.setSearchReveal({threadId:"history-a",itemId:289,query:"记录 289"}));
  await page.locator(".html-transcript-row").filter({hasText:/记录 289，/}).first().waitFor();
  assert.deepEqual(await counts(),[before[0]+1,before[1],before[2]]);
  const middle=await inspect();assert.equal(middle[1],96);
  await page.evaluate(()=>window.store.openThread("history-a",{viewOnly:true,refreshVisible:true}));
  assert.deepEqual(await inspect(),middle);
  await page.evaluate(async()=>{
    const s=window.store;
    s.syncVisiblePaneThreads(["history-a","history-b"]);
    await s.openThread("history-b",{viewOnly:true});
    window.oldA=window.viewsDone["history-a"];
    s.reloadPaneThread("history-a");
  });
  await page.waitForFunction(()=>window.viewsDone["history-a"]>window.oldA && window.store.paneThreads["history-a"]?.history?.after);
  assert.equal(await page.evaluate(()=>window.store.paneThreads["history-a"].items[0].id),middle[2]);
  await page.evaluate(async()=>{
    const s=window.store;await s.openThread("history-a",{viewOnly:true});s.syncVisiblePaneThreads(["history-a"]);
  });
  await page.getByRole("button",{name:"查看较新记录"}).click();
  await page.waitForFunction(()=>window.store.state.items.length===192);
  assert.equal((await inspect())[3],middle[3]+96);
  await page.evaluate(()=>window.store.loadAdjacentThreadHistory("history-a"));
  assert.equal((await inspect())[2],middle[2]-96);
  await page.getByRole("button",{name:"回到最新消息"}).click();
  await page.waitForFunction(()=>window.store.state.items[0]?.id===626);
  assert.deepEqual(await inspect(),["history-a",96,626,721]);assert.equal((await counts())[2],0);
  await page.evaluate(async()=>{
    await window.mockIPC({cmd:"truncate"});
    await window.store.loadAdjacentThreadHistory("history-a");
  });
  assert.deepEqual(await inspect(),["history-a",96,1,96]);
  console.log("PASS compiled SQLite + Nova ChatView: 96-row open, indexed one-call seek, both directions, live tail, split pane, raw lazy tools, scroll anchor, stale cursor");
} finally {
  native.stdin.end();
  await browser?.close();
  await server.close();
}
