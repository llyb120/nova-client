import assert from 'node:assert/strict';
import { test } from 'node:test';
import { writeFile,rm } from 'node:fs/promises';
import { createServer } from 'vite';
import { chromium } from 'playwright-core';

test('actual Composer shows an inert AGY history notice, while new Lyra chat remains selectable',async()=>{
 const name='agy-archive-fixture-'+process.pid;
 const executablePath=process.env.TEST_BROWSER||process.env.CHROMIUM_PATH;
 assert.ok(executablePath,'Set TEST_BROWSER to a Chromium executable');
 let server,browser;
 try{
  await writeFile(name+'.html','<meta charset=utf-8><meta name=viewport content="width=device-width,initial-scale=1"><div id="root"></div><script type=module src="/'+name+'.tsx"></script>');
  await writeFile(name+'.tsx',String.raw`
   import {render} from "@solidjs/web";
   import {Composer} from "./src/components/Composer";
   import {state,setState} from "./src/store";
   import "./src/app.css";
   const thread={id:"archive",title:"旧 AGY",agentKind:"antigravity",model:"old-native-model",items:[{type:"assistant",id:1,text:"保存的原始正文"}],createdAt:1,updatedAt:2};
   setState(s=>{s.currentId=thread.id;s.agentKind=thread.agentKind;s.items=thread.items;s.title=thread.title;s.model=thread.model;s.threads=[thread];s.settings={lyraEnabled:true,antigravityEnabled:true,simpleMode:false};});
   window.chooseLyra=()=>setState(s=>{s.currentId="new-chat";s.agentKind="lyra";s.model="new-agy/model";s.threads=[...s.threads,{id:"new-chat",title:"新会话",agentKind:"lyra",model:"new-agy/model",items:[],createdAt:3,updatedAt:3}];s.items=[];});
   window.savedArchive=()=>state.threads.find(t=>t.id==="archive");
   render(()=> <Composer/>,document.getElementById("root"));
  `);
  server=await createServer({server:{host:'127.0.0.1',port:0},optimizeDeps:{entries:[name+'.html']}});
  await server.listen();
  browser=await chromium.launch({executablePath,headless:true,args:['--no-sandbox']});
  for(const [width,height] of [[390,844],[1280,900]]){
   const page=await browser.newPage({viewport:{width,height}}),errors=[];
   page.on('pageerror',e=>errors.push(e.message));
   await page.addInitScript(()=>{
    const callbacks=[];window.calls=[];
    window.__TAURI_INTERNALS__={metadata:{currentWindow:{label:'main'},currentWebview:{label:'main'}},transformCallback:cb=>callbacks.push(cb)-1,invoke:async(command,args)=>{
     if(command==='plugin:event|listen')return args.handler;
     window.calls.push({command,args});return null;
    }};
   });
   await page.goto('http://127.0.0.1:'+server.httpServer.address().port+'/'+name+'.html');
   await page.getByRole('status').filter({hasText:'旧 Antigravity ACP 会话仅供查阅'}).waitFor();
   assert.equal(await page.locator('textarea.composer-input').count(),0,'no editable prompt for retired history');
   assert.equal(await page.locator('button.composer-btn.send').count(),0,'no old send action');
   const old=await page.evaluate(()=>window.savedArchive());
   assert.equal(old.agentKind,'antigravity');assert.equal(old.model,'old-native-model');assert.equal(old.items[0].text,'保存的原始正文');
   const calls=await page.evaluate(()=>window.calls);
   assert(!calls.some(x=>/warm_antigravity_draft|send_prompt|set_thread_agent|bind_thread_to_lyra/.test(x.command)),JSON.stringify(calls));
   await page.evaluate(()=>window.chooseLyra());
   await page.locator('textarea.composer-input').waitFor();
   assert.equal(await page.getByRole('status').filter({hasText:'旧 Antigravity ACP 会话仅供查阅'}).count(),0);
   assert.equal(await page.locator('button.composer-btn.send').count(),1,'new Lyra provider composer intact');
   assert.deepEqual(errors,[]);await page.close();
  }
 }finally{await browser?.close();await server?.close();await rm(name+'.html',{force:true});await rm(name+'.tsx',{force:true});}
});
