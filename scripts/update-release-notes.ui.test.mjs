// Actual Solid UpdateModal (+ store and CSS), synthetic updater IPC; never install.
import assert from "node:assert/strict";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { mkdir } from "node:fs/promises";
const html=`<!doctype html><meta charset=utf-8><style>html,body,#root{margin:0;height:100%}</style><div id=root></div>
<script type=module>
const [{render},{createComponent},{UpdateModal},responsive,store] = await Promise.all([
 import("@solidjs/web"), import("solid-js"), import("/src/components/UpdateModal.tsx"),
 import("/src/responsive.ts"),import("/src/store.ts"),import("/src/app.css")]);
responsive.initResponsiveLayout();store.initTheme();window.setUpdate=(value,staging=false)=>store.setState(s=>{
 s.update=value;s.updateStaging=staging;s.updateProgress=staging?{phase:"downloading",version:value.latest,downloaded:50,total:100,isDelta:true}:null;
});
window.setUpdate(window.fixture);render(()=>createComponent(UpdateModal,{show:true,onClose:()=>{window.closed=true}}),document.querySelector('#root'));window.ready=true;
</script>`;
const fixture={channel:"develop",current:"0.1.100",latest:"0.1.103",hasUpdate:true,staged:true,isDelta:true,size:1048576,deltaSize:1048576,fullSize:60000000,releaseNotes:{coversInstalledVersion:false,entries:[
 {version:"0.1.101",fromVersion:"0.1.99",rangeComplete:false,missingPrs:1,unknownCommits:2,omittedPrs:0,sameSource:false,summaries:["修复旧会话的附件显示","改善后台运行进度的反馈"]},
 {version:"0.1.102",fromVersion:"0.1.101",rangeComplete:true,missingPrs:0,unknownCommits:0,omittedPrs:0,sameSource:true,summaries:[]},
 {version:"0.1.103",fromVersion:"0.1.102",rangeComplete:true,missingPrs:0,unknownCommits:0,omittedPrs:0,sameSource:false,summaries:["增加多版本中文更新日志","优化多线并行的等待机制","修复模型选项在窄屏中的显示","改善长任务中的实时反馈"]}
]}};
const server=await createServer({logLevel:"error",cacheDir:"tmp/release-notes-ui-vite",server:{host:"127.0.0.1",port:0},plugins:[{name:"update-notes-fixture",configureServer(s){s.middlewares.use(async(req,res,next)=>{
 if(req.url!=="/__release_notes_test")return next();res.setHeader("content-type","text/html");res.end(await s.transformIndexHtml(req.url,html));
});}}]});
let browser;
try{
 await server.listen();
 browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH||process.env.TEST_BROWSER,chromiumSandbox:true});
 for(const [width,height] of [[1280,840],[390,640]]){
   const page=await browser.newPage({viewport:{width,height}});page.setDefaultTimeout(60000);
   await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
   await page.addInitScript(({fixture})=>{
     window.fixture=fixture;window.calls=[];let callback=0;window.__TAURI_EVENT_PLUGIN_INTERNALS__={unregisterListener(){}};
     window.__TAURI_INTERNALS__={metadata:{currentWindow:{label:"main"},currentWebview:{label:"main"}},transformCallback:()=>++callback,unregisterCallback(){},convertFileSrc:x=>x,
     async invoke(cmd,a={}){window.calls.push([cmd,a]);if(cmd==="plugin:event|listen")return ++callback;if(cmd==="apply_staged_update")throw Error("fixture only");return null;}};
   },{fixture});
   await page.goto(new URL("/__release_notes_test",server.resolvedUrls.local[0]).href);await page.waitForFunction(()=>window.ready);
   const modal=page.locator(".update-modal"), sections=modal.locator(".update-notes-version"), update=modal.getByRole("button",{name:"立即更新"});
   await sections.first().waitFor();assert.deepEqual(await sections.evaluateAll(es=>es.map(e=>e.getAttribute("aria-label"))),["版本 v0.1.103","版本 v0.1.102","版本 v0.1.101"]);
   assert.match(await modal.innerText(),/部分历史未登记/);assert.match(await modal.innerText(),/与上一发布的源码相同/);assert.match(await modal.innerText(),/1 项已合并的 PR 未登记中文摘要/);assert.match(await modal.innerText(),/2 项直接变更/);
   assert.equal(await update.isEnabled(),true);assert.equal(await update.evaluate(el=>{const r=el.getBoundingClientRect();return r.top>=0&&r.bottom<=innerHeight&&r.left>=0&&r.right<=innerWidth}),true,"update remains visible");
   assert.equal(await modal.evaluate(el=>el.getBoundingClientRect().right<=innerWidth&&el.getBoundingClientRect().left>=0),true);
   if(process.env.NOTES_SCREENSHOT_DIR){await mkdir(process.env.NOTES_SCREENSHOT_DIR,{recursive:true});await page.screenshot({path:`${process.env.NOTES_SCREENSHOT_DIR}/update-notes-${width}.png`});}
   const summary=modal.locator(".update-notes > summary");await summary.focus();await page.keyboard.press("Enter");assert.equal(await modal.locator("details").getAttribute("open"),null);await page.keyboard.press("Enter");assert.notEqual(await modal.locator("details").getAttribute("open"),null);
   await page.evaluate(()=>window.setUpdate({...window.fixture,releaseNotes:undefined}));await modal.getByText("本版本暂无可用的中文更新日志。").waitFor();assert.equal(await modal.locator(".update-notes").count(),0);assert.equal(await update.isEnabled(),true);
   await page.evaluate(()=>window.setUpdate({...window.fixture,staged:false},true));await modal.getByRole("progressbar").waitFor();assert.equal(await update.isEnabled(),false);assert.equal(await sections.count(),3);
   await page.evaluate(()=>window.setUpdate(window.fixture));await update.click();assert.equal(await page.evaluate(()=>window.calls.filter(([cmd])=>cmd==="apply_staged_update").length),1);
   console.log("PASS actual update dialog",width,"cross-version notes, honest gaps, keyboard collapse, legacy fallback, staging, original apply action");await page.close();
 }
}finally{await browser?.close();await server.close();}
