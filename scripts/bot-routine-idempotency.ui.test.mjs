import assert from "node:assert/strict";
import { createServer } from "vite";
import { chromium } from "playwright-core";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";

// Real renderer listener + production SQLite in CI. Only the scheduler's
// delivery and IPC boundary are simulated, including repeated callbacks.
const server=await createServer({root:process.cwd(),logLevel:"error",server:{host:"127.0.0.1",port:5240,strictPort:false}});
const storage=testHostStore();let browser;
try {
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH});
  let race;
  const storeCall=async op=>{
    if(race&&op.kind==="commit"&&op.append?.some(l=>l.text.includes("Concurrent writers"))){
      race.attempts.push(op.expected);
      if(race.attempts.length===1)await new Promise(resolve=>{
        race.release=resolve;
        setTimeout(resolve,8000).unref();
      });
      else race.release?.();
    }
    return storage.run(op);
  };
  const newPage=async()=>{
    const page=await browser.newPage();
    await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
    await page.exposeFunction("nativeBotStore",storeCall);
    await page.addInitScript(nativeFixture);
    await page.addInitScript(()=>{
    const api=window.__TAURI_INTERNALS__,cb=api.transformCallback,base=api.invoke,callbacks=new Map();
    api.transformCallback=(fn,...rest)=>{const id=cb(fn,...rest);callbacks.set(id,fn);return id;};
    api.invoke=async(name,args)=>{
      if(name==="plugin:event|listen"&&args.event==="bot:routine-report"){
        const fn=callbacks.get(args.handler);
        window.injectRoutine=payload=>fn({event:args.event,id:args.handler,payload});
      }
      if(name==="personal_bot_store"&&args.op?.kind==="commit"&&window.failRoutineCommit&&
         args.op.append?.some(l=>l.text.includes("Retry before commit"))){
        window.failRoutineCommit=false;throw Error("synthetic failure before SQLite commit");
      }
      const result=await base(name,args);
      // Simulate a renderer losing the acknowledgement after a committed
      // report. The next callback must not append the same durable result.
      if(name==="personal_bot_store"&&args.op?.kind==="commit"&&window.dropRoutineAck&&
         args.op.append?.some(l=>l.text.includes("ACK lost result"))){
        window.dropRoutineAck=false;throw Error("synthetic lost acknowledgement after SQLite commit");
      }
      return result;
    };
    });
    return page;
  };
  const ready=async page=>{
    await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
    await page.waitForFunction(()=>typeof window.injectRoutine==="function",undefined,{timeout:45000});
  };
  const page=await newPage();
  await ready(page);
  const first=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts");
    const a=await rt.prepareBotCreate(),b=await rt.prepareBotCreate(),runId=crypto.randomUUID();
    await rt.createBot("Routine A",a);
    await rt.createBot("Routine B",b);
    const evt={botId:a,taskId:"routine-test",taskName:"Routine",runId,status:"succeeded",threadId:"synthetic-thread",summary:"Same answer"};
    const read=id=>window.nativeBotStore({kind:"read",id});
    const total=async id=>(await read(id)).total;
    const inject=window.injectRoutine;
    const counts=[await total(a)];
    await inject(evt);counts.push(await total(a));
    const firstRow=(await read(a)).bot.lines.at(-1);
    await inject(evt);counts.push(await total(a));
    await Promise.all([inject(evt),inject(evt)]);counts.push(await total(a));
    // Same wording from a different execution is a real second receipt.
    await inject({...evt,runId:crypto.randomUUID()});counts.push(await total(a));
    // Per-Bot namespace: a synthetic equal run ID for another Bot must
    // not accidentally be suppressed by a global in-memory cache.
    await inject({...evt,botId:b});
    const other=await total(b);
    await inject({...evt,runId:crypto.randomUUID(),status:"failed",summary:"Failed answer"});
    const failed=(await read(a)).bot.lines.at(-1);counts.push(await total(a));
    await inject({...evt,runId:crypto.randomUUID(),draftOnly:true,summary:"Draft answer"});
    const draft=(await read(a)).bot.lines.at(-1);counts.push(await total(a));
    // Older native hosts may not carry an immutable run ID. Their two
    // identical reports cannot safely be guessed to be one run.
    const {runId:_,...legacy}=evt;
    await inject(legacy);await inject(legacy);counts.push(await total(a));
    const beforeFailedCommit=await total(a),retry={...evt,runId:crypto.randomUUID(),summary:"Retry before commit"};
    window.failRoutineCommit=true;await inject(retry);
    const afterFailedCommit=await total(a);
    await inject(retry);const afterRetry=await total(a);
    await inject(retry);const afterRetryReplay=await total(a);
    const beforeLost=await total(a),lost={...evt,runId:crypto.randomUUID(),summary:"ACK lost result"};
    window.dropRoutineAck=true;await inject(lost);
    const afterLost=await total(a);
    await inject(lost);
    const afterLostReplay=await total(a);
    const afterRead=(await read(a)).bot;
    const durableLost=afterRead.lines.filter(l=>l.text.includes("ACK lost result"));
    const lostVisible=rt.bots().find(x=>x.id===a).lines.some(l=>l.id===durableLost[0]?.id);
    // Force first receipt out of the 32-line renderer tail but retain the
    // actual SQLite history, then reload the renderer in the same profile.
    const {lines,...body}=afterRead;
    const expected=body.revision++;
    const append=Array.from({length:40},(_,i)=>({id:crypto.randomUUID(),role:"assistant",text:"Unrelated history "+i}));
    const totalAfterFill=await window.nativeBotStore({kind:"commit",id:a,expected,body,wake:false,changes:[],append});
    rt.select(a);
    return {a,b,evt,counts,other,firstRow,failed,draft,beforeFailedCommit,afterFailedCommit,afterRetry,afterRetryReplay,beforeLost,afterLost,afterLostReplay,lostVisible,lostIds:durableLost.map(l=>l.id),totalAfterFill};
  });
  // Two renderer-local queues against the same physical SQLite fixture.
  // Hold both commits before storage so the attempted expected revision is
  // the same. The duplicate cannot commit even across independent locks.
  const second=await newPage();
  try {
    await ready(second);
    const evt={...first.evt,runId:await page.evaluate(()=>crypto.randomUUID()),summary:"Concurrent writers"};
    race={attempts:[]};
    const before=(await storage.run({kind:"read",id:first.a})).total;
    await Promise.all([page,second].map(p=>p.evaluate(payload=>window.injectRoutine(payload),evt)));
    const committed=(await storage.run({kind:"read",id:first.a}));
    const attempts=race.attempts;
    race=undefined;
    await Promise.all([page,second].map(p=>p.evaluate(payload=>window.injectRoutine(payload),evt)));
    const replay=(await storage.run({kind:"read",id:first.a}));
    first.race={before,committed:committed.total,replay:replay.total,attempts,
      rows:replay.bot.lines.filter(l=>l.text.includes("Concurrent writers")).map(l=>l.id)};
  } finally {await second.close();}
  await ready(page);
  const after=await page.evaluate(async({a,b,evt,firstRow,totalAfterFill})=>{
    const read=id=>window.nativeBotStore({kind:"read",id});
    const before=await read(a);
    const paged=!before.bot.lines.some(l=>l.id===firstRow.id);
    const original=await window.nativeBotStore({kind:"line",id:a,line:firstRow.id});
    await window.injectRoutine({...evt,summary:"Unexpected altered duplicate"});
    const replay=await read(a);
    await window.injectRoutine({...evt,runId:crypto.randomUUID()});
    const distinct=await read(a);
    // Removing the recipient does not let a late callback recreate it.
    const {bot}=await read(b);
    const rt=await import("/src/bots/runtime.ts");
    await rt.removeBot(b,bot.revision);
    await window.injectRoutine({...evt,botId:b});
    return {paged,original,pre:before.total,replay:replay.total,distinct:distinct.total,removed:await read(b),totalAfterFill};
  },first);
  console.log("ROUTINE_RECEIPTS "+JSON.stringify({first,after}));
  assert.deepEqual(first.counts,[0,1,1,1,2,3,4,6],"duplicate callbacks must not increment the same Bot's timeline");
  assert.equal(first.other,1);
  assert.equal(first.firstRow.workUpdate,"done");
  assert.equal(first.firstRow.task,"synthetic-thread");
  assert.equal(first.failed.workUpdate,"failed");assert.match(first.failed.text,/\u5f02\u5e38/);
  assert.equal(first.draft.workUpdate,"done");assert.match(first.draft.text,/\u8349\u7a3f\u5f85\u786e\u8ba4/);
  assert.equal(first.afterFailedCommit,first.beforeFailedCommit);
  assert.equal(first.afterRetry,first.beforeFailedCommit+1);assert.equal(first.afterRetryReplay,first.afterRetry);
  assert.equal(first.beforeLost+1,first.afterLost);assert.equal(first.afterLostReplay,first.afterLost);
  assert.equal(first.lostIds.length,1);assert.equal(first.lostVisible,true);
  assert.equal(first.race.attempts.length,2,"both independent renderers reached CAS");
  assert.equal(first.race.attempts[0],first.race.attempts[1]);
  assert.equal(first.race.before,first.totalAfterFill);
  assert.equal(first.race.committed,first.race.before+1);
  assert.equal(first.race.replay,first.race.committed);assert.equal(first.race.rows.length,1);
  assert.equal(after.paged,true);assert.deepEqual(after.original,first.firstRow);
  assert.equal(after.pre,first.race.replay);assert.equal(after.replay,after.pre);
  assert.equal(after.distinct,after.pre+1);assert.equal(after.removed,null);
  console.log("PASS routine report: per-Bot run identity, concurrent replay, committed-lost ACK, paged history and renderer restart; new/legacy runs and outcome/link preserved");
} finally {await browser?.close();storage.close();await server.close();}
