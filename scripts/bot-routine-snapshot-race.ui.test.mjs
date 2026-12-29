import assert from "node:assert/strict";
import { createServer } from "vite";
import { chromium } from "playwright-core";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";

// Two independent real renderers, one physical SQLite fixture. Hold a
// read/line response after the database query (never hold a transaction)
// to reproduce updates between the snapshot and exact receipt lookup.
const server=await createServer({root:process.cwd(),logLevel:"error",server:{host:"127.0.0.1",port:5242,strictPort:false}});
const storage=testHostStore();let browser,gate;
function arm(kind,id){
  assert.equal(gate,undefined);
  let seen,release;
  const hit=new Promise(resolve=>{seen=resolve;});
  const resume=new Promise(resolve=>{release=resolve;});
  const timer=setTimeout(release,15000);timer.unref();
  const current={kind,id,seen,resume,hit,release:()=>{clearTimeout(timer);release();}};
  gate=current;
  return current;
}
async function storeCall(op,label){
  const value=await storage.run(op);
  if(label==="lag"&&gate&&op.kind===gate.kind&&op.id===gate.id){
    const g=gate;gate=undefined;g.seen(value);await g.resume;
  }
  return value;
}
try {
  await server.listen();browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH});
  async function open(label){
    const p=await browser.newPage();
    await p.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
    await p.exposeFunction("nativeBotStore",op=>storeCall(op,label));
    await p.addInitScript(nativeFixture);
    await p.addInitScript(()=>{
      const api=window.__TAURI_INTERNALS__,cb=api.transformCallback,base=api.invoke,callbacks=new Map();
      api.transformCallback=(fn,...rest)=>{const id=cb(fn,...rest);callbacks.set(id,fn);return id;};
      api.invoke=async(name,args)=>{
        if(name==="plugin:event|listen"&&args.event==="bot:routine-report"){
          const fn=callbacks.get(args.handler);window.injectRoutine=payload=>fn({event:args.event,id:args.handler,payload});
        }
        return base(name,args);
      };
    });
    await p.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
    await p.waitForFunction(()=>typeof window.injectRoutine==="function",undefined,{timeout:45000});
    return p;
  }
  const lag=await open("lag"), writer=await open("writer");
  const cases=[];
  for(const scenario of ["lookup","updated","deleted"]){
    const payload=await lag.evaluate(async scenario=>{
      const rt=await import("/src/bots/runtime.ts"),id=await rt.prepareBotCreate();
      await rt.createBot("Snapshot "+scenario,id);
      const evt={botId:id,taskId:"routine-test",taskName:"Snapshot",runId:crypto.randomUUID(),
        status:"succeeded",summary:"Initial "+scenario};
      await window.injectRoutine(evt);
      return {...evt,runId:crypto.randomUUID(),summary:"Raced receipt "+scenario};
    },scenario);
    const id=payload.botId;
    const read=arm("read",id);
    const pending=lag.evaluate(p=>window.injectRoutine(p),payload);
    try{
      const old=await read.hit;
      assert.equal(old.total,1);
      await writer.evaluate(p=>window.injectRoutine(p),payload);
      const committed=await storage.run({kind:"read",id});
      assert.equal(committed.total,2);
      let lookupId;
      if(scenario!=="lookup"){
        const line=arm("line",id);
        read.release();
        try {
          const lookup=await line.hit;
          assert.match(lookup.text,/Raced receipt/);
          lookupId=lookup.id;
          if(scenario==="updated"){
            await writer.evaluate(p=>window.injectRoutine({...p,runId:crypto.randomUUID(),summary:"Later update"}),payload);
          } else {
            await writer.evaluate(async ({id,revision})=>(await import("/src/bots/runtime.ts")).removeBot(id,revision),
              {id,revision:committed.bot.revision});
          }
        } finally {line.release();}
      } else read.release();
      await pending;
      const persisted=await storage.run({kind:"read",id});
      const rendered=await lag.evaluate(id=>{
        return import("/src/bots/runtime.ts").then(r=>{
          const bot=r.bots().find(x=>x.id===id);
          return {present:!!bot,total:bot?.lines.length??0,text:bot?.lines.map(l=>l.text)??[],indexed:r.directory().some(x=>x.id===id)};
        });
      },id);
      cases.push({scenario,lookupId,oldTotal:old.total,persistedTotal:persisted?.total??0,rendered});
    } finally {read.release();}
  }
  console.log("SNAPSHOT_RACE_RECEIPTS "+JSON.stringify(cases));
  assert.equal(cases[0].persistedTotal,2);
  assert.equal(cases[0].rendered.total,2);
  assert.ok(cases[0].rendered.text.some(t=>t.includes("Raced receipt")));
  assert.equal(cases[1].persistedTotal,3);
  assert.equal(cases[1].rendered.total,3);
  assert.ok(cases[1].rendered.text.some(t=>t.includes("Later update")));
  assert.equal(cases[2].persistedTotal,0);
  assert.equal(cases[2].rendered.present,false);
  assert.equal(cases[2].rendered.indexed,false);
  console.log("PASS exact durable routine lookup repairs stale renderer, preserves newer updates and does not resurrect deleted Bot");
}finally{gate?.release();await browser?.close();storage.close();await server.close();}
