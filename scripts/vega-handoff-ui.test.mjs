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
  server=await createServer({server:{port:0,host:"127.0.0.1"},optimizeDeps:{entries:[name+".html"]}});
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||undefined});
  const page=await browser.newPage({viewport:{width:1180,height:860}});
  page.setDefaultTimeout(10000);
  page.on("pageerror",e=>console.error(e));
  await page.addInitScript(()=>{
    localStorage.setItem("fd:theme","fate-saber");
    window.calls=[];window.confirmations=[];window.configured=true;window.accept=false;window.failedDraft=true;
    const route=(server,target,targetType="employee")=>({server,target,targetType,scope:"scope_"+server,endpoint:"endpoint_"+server,legacy:false});
    const mk=(key,title,targetName,status,canPreview=true)=>({
      key,taskId:key,title,targetName,status,canPreview,canTake:false,source:"employee",route:route("export1","bot-one"),repo:"https://git.example/team/example.git",ref:"refs/heads/main",
    });
    const rows=[mk("bad","损坏工作区","主 Bot","waiting"),mk("pickup","实机收尾","主 Bot","waiting"),mk("done","已交付测试报告","历史 Bot","done",false)];
    const targets=[
      {key:"first",name:"重名",type:"employee",canVerify:true,route:route("export1","bot-one")},
      {key:"other",name:"重名",type:"employee",canVerify:true,route:route("export2","bot-two")},
      {key:"group",name:"验证室",type:"group",canVerify:true,route:route("export2","team-group","group")},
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
            return {tasks:[mk("history","上月归档任务","历史 Bot","done",false)],partial:false};
          case "poll":return null;
          case "options":return {model:"provider/small",links:[{source:"src",id:"persist",state:"reported",result:"部分交付 · Android 未验证"}]};
          case "preview":
            if(args.input.taskId==="bad"){await new Promise(r=>setTimeout(r,280));throw new Error("ENOENT: /private/vega/.git");}
            return {matchedLocal:"/private/nova",receipt:{taskId:"pickup",repo:"https://git.example/team/example.git",ref:"refs/heads/main",sha:"c".repeat(40),files:["sample.txt"],bytes:10,digest:"d",evidence:[],remaining:["登录"],unverified:["GUI"]}};
          case "draft":
            if(window.failedDraft){window.failedDraft=false;throw "ENOENT: /private/vega/.git";}
            return {checks:["npm test"],stage:"stage1",criteria:"两个条件",executor:"worker-first",executorName:"独立验收 Bot",before:{repo:"https://git.example/team/example.git",head:"c".repeat(40),files:[{path:"sample.txt",allowed:true,diff:"delta"},{path:".env",allowed:false}]}};
          case "log":return "vega.json";
          case "verify":
          case "take":throw new Error("test stop · "+args.op);
          default:throw Error("unexpected Vega action "+args.op);
        }
      }
    };
  });
  await page.goto(server.resolvedUrls.local[0]+name+".html");
  const dialog=page.getByRole("dialog");
  const receive=page.getByRole("button",{name:"从 Vega 接回",exact:true});
  const send=page.getByRole("button",{name:"交给 Vega 验证",exact:true});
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
    assert.equal(await dialog.getByText("MCP 连接",{exact:true}).count(),0);
    assert.equal(await dialog.getByRole("button",{name:/已交付测试报告/}).count(),1);
    await page.keyboard.press("Escape");
    await dialog.waitFor({state:"detached"});
  }
  await receive.click();
  const search=dialog.getByRole("searchbox");
  await search.fill("已交付");
  assert.equal(await dialog.getByRole("button",{name:/实机收尾/}).count(),0);
  await search.fill("上月");
  await search.press("Enter");
  await dialog.getByRole("button",{name:/上月归档任务/}).waitFor();
  await search.clear();
  await dialog.getByRole("button",{name:/损坏工作区/}).click();
  await page.waitForFunction(()=>window.calls.some(c=>c.op==="preview" && c.input.taskId==="bad"));
  await dialog.getByRole("button",{name:/实机收尾/}).click();
  await dialog.getByText(/验证证据与交接产物/).waitFor();
  await page.waitForTimeout(330);
  assert.equal(await dialog.getByRole("alert").count(),0);
  assert.equal(await dialog.getByText("/private/nova").count(),0);
  assert.equal(await dialog.getByRole("button",{name:"确认接回"}).isDisabled(),true);
  await dialog.getByRole("radio",{name:"新建独立 worktree"}).check();
  await page.evaluate(()=>window.accept=true);
  await click("确认接回");
  await dialog.getByText(/test stop · take/).waitFor();
  assert.equal(await page.evaluate(()=>window.calls.find(c=>c.op==="take").input.worktree),true);
  await click("取消");
  await send.click();
  await dialog.getByText(/provider\/small/).waitFor();
  assert.match(await dialog.locator('select').innerText(),/重名 · Bot · export1[\s\S]*重名 · Bot · export2/);
  await dialog.locator('select').selectOption("group");
  await dialog.getByRole("textbox",{name:/任务目标/}).fill("验收条件");
  await click("新建 Stage 并整理清单");
  await dialog.getByRole("alert").getByText(/未找到可用 Git 仓库/).waitFor();
  assert.equal(await dialog.getByText("处理中…").count(),0);
  assert.equal(await dialog.getByText("/private/vega/.git").count(),0);
  await click("新建 Stage 并整理清单");
  await dialog.getByText(/独立验收 Bot/).waitFor();
  assert.equal(await dialog.getByRole("checkbox").last().isDisabled(),true);
  await dialog.getByRole("checkbox").first().check();
  await dialog.getByRole("textbox",{name:"提交说明"}).fill("fix selected");
  await page.evaluate(()=>window.accept=false);
  await click("确认提交、推送并送验");
  assert.equal(await page.evaluate(()=>window.calls.some(c=>c.op==="verify")),false);
  await page.evaluate(()=>window.accept=true);
  await click("确认提交、推送并送验");
  await dialog.getByText(/test stop · verify/).waitFor();
  const wire=await page.evaluate(()=>({sent:window.calls.find(c=>c.op==="verify").input,confirm:JSON.stringify(window.confirmations)}));
  assert.equal(wire.sent.server,"export2");
  assert.equal(wire.sent.target,"team-group");
  assert.equal(wire.sent.targetType,"group");
  assert.match(wire.confirm,/验证室/);
  assert.match(wire.confirm,/独立验收 Bot/);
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
  console.log("Vega real Home/Composer: theme widths, keyboard/search, cached catalog, exact group, errors, config invalidation and Web exclusion passed");
} finally {
  await browser?.close();
  await server?.close();
  for(const suffix of ["html","tsx"]) await rm(name+"."+suffix,{force:true});
}
