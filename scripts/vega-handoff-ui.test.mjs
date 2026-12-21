import { chromium } from "playwright-core";
import { createServer } from "vite";
import assert from "node:assert/strict";
import { writeFile, rm } from "node:fs/promises";

const name = "vega-check-" + process.pid;
let browser, server;
try {
  await writeFile(name+".html", '<meta charset=utf-8><meta name=viewport content="width=device-width,initial-scale=1"><div id="root"></div><script type=module src="/'+name+'.tsx"></script>');
  await writeFile(name+".tsx",`
    import {render} from "@solidjs/web";
    import {HomeView} from "./src/components/HomeView";
    import {Composer} from "./src/components/Composer";
    import {VegaHandoff} from "./src/components/VegaHandoff";
    import {localDesktop} from "./src/vegaAvailability";
    import "./src/app.css";
    import {trackVegaAvailability} from "./src/vegaAvailability";
    render(()=>{trackVegaAvailability();return localDesktop() ? <><HomeView/><Composer vegaSource="src"/></> : <VegaHandoff project="/demo"/>},document.querySelector("#root"));
  `);
  server=await createServer({server:{port:0,strictPort:false,host:"127.0.0.1"},optimizeDeps:{entries:[name+".html"]}});
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||undefined});
  const page=await browser.newPage({viewport:{width:1180,height:860}});
  page.setDefaultTimeout(10000);
  page.on("pageerror",e=>console.error(e));
  await page.addInitScript(()=>{
    localStorage.setItem("fd:theme","fate-saber");
    window.calls=[];window.confirmations=[];window.configured=true;window.accept=false;
    const route=(server,target,targetType="employee")=>({server,target,targetType,scope:"scope_"+server,endpoint:"endpoint_"+server,legacy:false});
    const mk=(key,title,targetName,status,extra={})=>({
      key,taskId:key,title,targetName,status,canPreview:true,canTake:true,source:"employee",route:route("export1","bot-one"),...extra,
    });
    const rows=[
      mk("bad","暂不可读任务","主 Bot","waiting"),
      mk("pickup","实机收尾","主 Bot","waiting",{repo:"https://git.example/team/example.git",branch:"feat/login"}),
      mk("plain","竞品调研摘要","通用 Bot","done"),
    ];
    const targets=[
      {key:"first",name:"重名",type:"employee",canVerify:true,route:route("export1","bot-one")},
      {key:"other",name:"重名",type:"employee",canVerify:true,route:route("export2","bot-two")},
      {key:"group",name:"协作群",type:"group",canVerify:true,route:route("export2","team-group","group")},
    ];
    const callbacks=[];
    window.__TAURI_INTERNALS__={
      metadata:{currentWindow:{label:"main"},currentWebview:{label:"main"}},
      transformCallback:cb=>callbacks.push(cb)-1,
      invoke:async(cmd,args)=>{
        if(cmd==="plugin:event|listen"){
          if(args.event==="lyra:config-changed") window.configSaved=()=>callbacks[args.handler]?.({event:args.event,payload:{}});
          return args.handler;
        }
        if(cmd==="plugin:dialog|message"){window.confirmations.push(args);return window.accept?"Ok":"Cancel";}
        if(cmd==="scratch_dir") return "/tmp/nova-fixture";
        if(cmd==="is_git_repo") return false;
        if(cmd!=="vega_action") return [];
        window.calls.push(args);
        switch(args.op){
          case "catalog":
          case "catalog_refresh":
            return window.configured?{available:true,status:"ready",targets,tasks:rows}:{available:false,status:"empty",targets:[],tasks:[]};
          case "catalog_search":
            await new Promise(r=>setTimeout(r,40));
            return {tasks:[mk("history","上月归档任务","历史 Bot","done")],partial:false};
          case "poll":return null;
          case "options":return {model:"provider/small",git:{repo:"https://git.example/team/example.git",branch:"feat/login"},links:[{source:"src",id:"persist",state:"reported",result:"部分完成 · Android 未验证"}]};
          case "preview":
            if(args.input.taskId==="bad"){await new Promise(r=>setTimeout(r,200));throw new Error("暂时不可读");}
            if(args.input.taskId==="plain") return {matchedLocal:"/tmp/nova-fixture",receipt:{taskId:"plain",title:"竞品调研摘要",status:"done",conclusion:"竞品摘要已整理"}};
            return {matchedLocal:"/private/nova",receipt:{taskId:"pickup",title:"实机收尾",status:"waiting",repo:"https://git.example/team/example.git",branch:"feat/login",conclusion:"单测完成",remaining:["登录"],unverified:["GUI"]}};
          case "draft":
            return {stage:"stage1",model:"provider/small",criteria:"整理后的交接清单"};
          case "log":return "vega.json";
          case "verify":
          case "take":throw new Error("test stop · "+args.op);
          default:throw Error("unexpected Vega action "+args.op);
        }
      }
    };
  });
  await page.goto(server.resolvedUrls.local[0]+name+".html",{timeout:30000});
  const dialog=page.getByRole("dialog");
  const receive=page.getByRole("button",{name:"从 Vega 接回",exact:true});
  const send=page.getByRole("button",{name:"交给 Vega",exact:true});
  const click=(name)=>dialog.getByRole("button",{name,exact:true}).click();
  await receive.waitFor();
  await send.waitFor();
  assert.equal(await receive.evaluate(el=>!!el.closest(".home-composer .composer-actions")),true);
  assert.equal(await send.evaluate(el=>!!el.closest(".composer-actions")),true);
  await page.waitForFunction(()=>window.calls.some(c=>c.op==="catalog_refresh"));
  assert.deepEqual(await page.evaluate(()=>[...new Set(window.calls.map(x=>x.op))].sort()),["catalog","catalog_refresh","poll"]);
  for(const [theme,width] of [["fate-saber",390],["fate-archer",900],["ink-light",430]]){
    await page.setViewportSize({width,height:760});
    await page.evaluate(theme=>document.documentElement.dataset.theme=theme,theme);
    const box=await receive.boundingBox();
    assert.ok(box.width<=145 && box.x>=0 && box.x+box.width<=width,JSON.stringify({theme,width,box}));
    await receive.focus();
    await page.keyboard.press("Enter");
    await dialog.waitFor();
    assert.equal(await dialog.getByRole("searchbox").evaluate(el=>el===document.activeElement),true);
    assert.equal(await dialog.getByRole("button",{name:/竞品调研摘要/}).count(),1);
    await page.keyboard.press("Escape");
    await dialog.waitFor({state:"detached"});
  }
  await receive.click();
  const search=dialog.getByRole("searchbox");
  await search.fill("竞品");
  assert.equal(await dialog.getByRole("button",{name:/实机收尾/}).count(),0);
  await search.fill("上月");
  await search.press("Enter");
  await dialog.getByRole("button",{name:/上月归档任务/}).waitFor();
  await search.clear();
  // Stale preview error is ignored after switching to another task.
  await dialog.getByRole("button",{name:/暂不可读任务/}).click();
  await page.waitForFunction(()=>window.calls.some(c=>c.op==="preview" && c.input.taskId==="bad"));
  await dialog.getByRole("button",{name:/竞品调研摘要/}).click();
  await dialog.getByText(/竞品摘要已整理/).waitFor();
  await page.waitForTimeout(260);
  assert.equal(await dialog.getByRole("alert").count(),0);
  // Non-Git task is directly takeable without worktree radios.
  assert.equal(await dialog.getByRole("radio").count(),0);
  assert.equal(await dialog.getByRole("button",{name:"确认接回"}).isDisabled(),false);
  await dialog.getByRole("button",{name:/实机收尾/}).click();
  await dialog.getByText(/分支：feat\/login/).waitFor();
  await page.evaluate(()=>window.accept=true);
  await click("确认接回");
  await dialog.getByText(/test stop · take/).waitFor();
  assert.equal(await page.evaluate(()=>window.calls.find(c=>c.op==="take").input.cwd),"/private/nova");
  await click("取消");

  await send.click();
  await dialog.getByText(/用轻量模型整理/).waitFor();
  assert.match(await dialog.locator('select').innerText(),/重名 · Bot · export1[\s\S]*重名 · Bot · export2/);
  await dialog.locator('select').selectOption("group");
  assert.equal(await dialog.getByRole("textbox",{name:/仓库/}).inputValue(),"https://git.example/team/example.git");
  assert.equal(await dialog.getByRole("textbox",{name:/分支/}).inputValue(),"feat/login");
  await dialog.getByRole("textbox",{name:/任务说明/}).fill("请核对登录超时逻辑");
  await dialog.getByRole("button",{name:/用轻量模型整理/}).click();
  await page.waitForFunction(()=>window.calls.some(c=>c.op==="draft"));
  assert.equal(await dialog.getByRole("textbox",{name:/任务说明/}).inputValue(),"整理后的交接清单");
  await page.evaluate(()=>window.accept=false);
  await click("发送给 Vega");
  assert.equal(await page.evaluate(()=>window.calls.some(c=>c.op==="verify")),false);
  await page.evaluate(()=>window.accept=true);
  await click("发送给 Vega");
  await dialog.getByText(/test stop · verify/).waitFor();
  const wire=await page.evaluate(()=>({sent:window.calls.find(c=>c.op==="verify").input,confirm:JSON.stringify(window.confirmations)}));
  assert.equal(wire.sent.server,"export2");
  assert.equal(wire.sent.target,"team-group");
  assert.equal(wire.sent.repo,"https://git.example/team/example.git");
  assert.equal(wire.sent.branch,"feat/login");
  assert.equal(wire.sent.stage,"stage1");
  assert.match(wire.confirm,/协作群/);
  assert.match(wire.confirm,/feat\/login/);
  await page.evaluate(()=>{window.configured=false;window.configSaved();});
  await receive.waitFor({state:"detached"});
  assert.equal(await dialog.count(),0);
  await page.evaluate(()=>{window.configured=true;window.dispatchEvent(new Event("focus"));});
  await receive.waitFor();
  await page.addInitScript(()=>Object.defineProperty(window,"__TAURI_INTERNALS__",{get:()=>undefined,set:()=>{},configurable:true}));
  await page.reload();
  await page.waitForLoadState("networkidle");
  assert.equal(await receive.count(),0);
  assert.deepEqual(await page.evaluate(()=>window.calls),[]);
  console.log("Vega real Home/Composer: text handoff, optional repo/branch, non-git take, search, config invalidation and Web exclusion passed");
} finally {
  await browser?.close();
  await server?.close();
  for(const suffix of ["html","tsx"]) await rm(name+"."+suffix,{force:true});
}
