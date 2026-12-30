// Real Composer -> store -> synthetic desktop IPC. Only a deliberately slow local
// file read and native backend are replaced; no real user file/account is used.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright-core";
import { createServer } from "vite";

const html = `<!doctype html><meta charset="utf-8"><div id="root"></div>
<script type="module">
const [{render},{createComponent},{Composer},store,{initResponsiveLayout},drafts,queue] = await Promise.all([
 import("@solidjs/web"),import("solid-js"),import("/src/components/Composer.tsx"),
 import("/src/store.ts"),import("/src/responsive.ts"),import("/src/promptDraft.ts"),import("/src/promptQueue.ts"),import("/src/app.css")]);
initResponsiveLayout();store.initTheme();Object.assign(window,{store,drafts,queue});
store.setState(s=>{s.threads=Object.values(window.db).map(({items,...t})=>t);});
render(()=>createComponent(Composer,{}),document.querySelector("#root"));
await store.openThread("a",{viewOnly:true});window.ready=true;
</script>`;
const server=await createServer({logLevel:"error",server:{host:"127.0.0.1",port:5268,strictPort:false},
 plugins:[{name:"composer-attachment-race",configureServer(s){s.middlewares.use(async(req,res,next)=>{
  if(req.url!=="/__composer_attachment_race")return next();res.setHeader("content-type","text/html");res.end(await s.transformIndexHtml(req.url,html));
 });}}]});
const executablePath=[process.env.TEST_BROWSER,process.env.CHROMIUM_PATH,"/usr/bin/chromium",
 "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"].find(p=>p&&existsSync(p));
let browser;
try {
 await server.listen();
 browser=await chromium.launch({executablePath,chromiumSandbox:true});
 const page=await browser.newPage({viewport:{width:1280,height:820}});
 await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
 await page.addInitScript(()=>{
  const db=window.db={};
  for(const id of ["a","b"])db[id]={id,title:"Fixture "+id,cwd:"/fixture",createdAt:1,updatedAt:1,
    agentKind:"lyra",model:"agy/fixture",running:false,unreadTurns:0,items:[],historyRevision:"r1-"+id};
  const callbacks=new Map();let callback=0;
  window.calls=[];
  window.__TAURI_EVENT_PLUGIN_INTERNALS__={unregisterListener(){}};
  window.__TAURI_INTERNALS__={
   metadata:{currentWindow:{label:"main"},currentWebview:{label:"main"}},
   transformCallback:fn=>{callbacks.set(++callback,fn);return callback;},unregisterCallback:id=>callbacks.delete(id),convertFileSrc:x=>x,
   async invoke(cmd,a={}){
    window.calls.push([cmd,structuredClone(a)]);const t=db[a.threadId];
    if(cmd==="get_thread_view")return {...t,historyBefore:null,historyAfter:null};
    if(cmd==="get_thread")return structuredClone(t);
    if(cmd==="get_model_options")return {configOptions:[{id:"model",options:[{value:"agy/fixture",name:"AGY Fixture",_meta:{"nova.ai/nativeAcp":true}}]}],modes:null};
    if(cmd==="directory_exists")return true;
    if(cmd==="get_relay_status")return {enabled:false,connected:false};
    if(cmd==="plugin:event|listen")return ++callback;
    if(cmd==="read_local_attachment")throw new Error("test uses actual browser File conversion");
    if(/^(list_|get_logs|get_relay_inbox|get_prompt_history|migrate_)/.test(cmd))return [];
    return null;
   }};
  // Gate the exact Blob-head read used by actual blobToNormalizedAttachment,
  // not an arbitrary delay or fake completed image.
  const nativeRead=Blob.prototype.arrayBuffer;
  window.holdNextBlobRead=false;
  Blob.prototype.arrayBuffer=async function(){
    if(window.holdNextBlobRead){
      window.holdNextBlobRead=false;
      try { await new Promise((resolve,reject)=>window.finishBlobRead=(fail=false)=>fail?reject(new Error("synthetic read failed")):resolve()); }
      finally { window.finishBlobRead=null; }
    }
    return nativeRead.call(this);
  };
  window.pasteFixture=(label="one")=>{
    const bytes=Uint8Array.from(atob("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Y9ZfwAAAABJRU5ErkJggg=="),c=>c.charCodeAt(0));
    const dt=new DataTransfer();dt.items.add(new File([bytes],label+".png",{type:"image/png"}));
    dt.items.add(new File(["exact-"+label],label+".txt",{type:"text/plain"}));
    document.querySelector(".composer textarea").dispatchEvent(new ClipboardEvent("paste",{bubbles:true,cancelable:true,clipboardData:dt}));
  };
 });
 await page.goto(new URL("/__composer_attachment_race",server.resolvedUrls.local[0]).href);await page.waitForFunction(()=>window.ready);
 const textarea=page.locator(".composer textarea");
 const send=page.locator(".composer-btn.send");
 const calls=()=>page.evaluate(()=>window.calls.filter(x=>x[0]==="send_prompt").map(x=>x[1]));
 const settle=()=>page.evaluate(async()=>{for(let i=0;i<4;i++)await new Promise(requestAnimationFrame);});
 const holdPaste=async label=>{await page.evaluate(label=>{window.holdNextBlobRead=true;window.pasteFixture(label)},label);await page.waitForFunction(()=>typeof window.finishBlobRead==="function");};
 const release=async fail=>{await page.evaluate(f=>window.finishBlobRead(f),!!fail);await page.waitForFunction(()=>window.finishBlobRead===null);await settle();};
 const go=async id=>{await page.evaluate(id=>window.store.openThread(id,{viewOnly:true}),id);await page.waitForFunction(id=>window.store.state.currentId===id,id);await settle();};

 await textarea.fill("native ACP input");
 await holdPaste("first");
 assert.equal(await send.isDisabled(),true,"send button must be disabled while reading");
 await textarea.press("Enter");
 assert.equal((await calls()).length,0,"Enter must not send a truncated draft");
 assert.equal(await textarea.inputValue(),"native ACP input");
 await release();
 await page.waitForFunction(()=>document.querySelectorAll(".composer .image-chip").length===2);
 await send.click();
 await page.waitForFunction(()=>window.calls.some(x=>x[0]==="send_prompt"));
 const sent=(await calls())[0];assert.equal(sent.threadId,"a");assert.equal(sent.text,"native ACP input");
 assert.deepEqual(sent.images.map(x=>[x.name,x.mimeType]),[["first.png","image/png"],["first.txt","text/plain"]]);
 assert.equal(Buffer.from(sent.images[1].data,"base64").toString(),"exact-first");
 console.log("PASS actual read pending -> Enter and button protected -> exact image+file IPC");

 // Switch during read: no blocking the new composer and no cross-session injection.
 await page.evaluate(()=>window.store.setState(s=>{s.running.a=false}));
 await textarea.fill("A retained draft");await holdPaste("stale-a");
 await go("b");await textarea.fill("B independent");
 assert.equal(await send.isDisabled(),false,"B must not be blocked by A's cancelled read");
 await release();await settle();
 assert.equal(await page.locator(".composer .image-chip").count(),0,"late A attachments must not enter B");
 assert.equal(await textarea.inputValue(),"B independent");
 await go("a");assert.equal(await textarea.inputValue(),"A retained draft");
 assert.equal(await page.locator(".composer .image-chip").count(),0);
 console.log("PASS switching cancels outstanding read without cross-session leak; origin text retained");

 // Failure must release the pending gate (the second file can still complete).
 await holdPaste("failed");
 await release(true);await page.waitForFunction(()=>document.querySelectorAll(".composer .image-chip").length===1);
 assert.equal(await send.isDisabled(),false,"reading failure releases pending state");
 assert.match(await page.locator(".composer .file-chip").innerText(),/failed.txt/);
 console.log("PASS failed image read releases gate and preserves successful file");

 // Queue through the actual running Composer; no queue creation while reading.
 await page.evaluate(()=>window.store.setState(s=>{s.running.a=true}));
 await textarea.fill("queue fixture");await holdPaste("queued");
 await textarea.press("Enter");assert.equal(await page.evaluate(()=>window.queue.queuedPrompts().length),0);
 await release();await page.waitForFunction(()=>document.querySelectorAll(".composer .image-chip").length===3);
 await textarea.press("Enter");await page.waitForFunction(()=>window.queue.queuedPrompts().length===1);
 const queued=await page.evaluate(()=>window.queue.queuedPrompts()[0]);
 assert.equal(queued.threadId,"a");assert.equal(queued.text,"queue fixture");
 assert.deepEqual(queued.images.map(x=>x.name),["failed.txt","queued.png","queued.txt"]);
 console.log("PASS pending queued prompt retains all attachments");
} finally {await browser?.close();await server.close();}
