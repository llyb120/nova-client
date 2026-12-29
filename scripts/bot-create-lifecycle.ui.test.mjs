import assert from "node:assert/strict";
import { createServer } from "vite";
import { chromium } from "playwright-core";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";

// Real paired-host request handler and compiled SQLite (CI). This isolated
// red test concerns a stale creation intent, not routine run deduplication.
const server=await createServer({root:process.cwd(),logLevel:"error",server:{host:"127.0.0.1",port:5241,strictPort:false}});
const storage=testHostStore();let browser;
try {
  await server.listen();browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH});
  const page=await browser.newPage();
  await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
  const localOps=[];let failPrepare=false;
  await page.exposeFunction("nativeBotStore",async op=>{
    if(op.kind==="prepareCreate"&&failPrepare){failPrepare=false;throw Error("synthetic grant preparation failure");}
    const result=await storage.run(op);
    if(op.kind==="prepareCreate"||op.kind==="cancelCreate"||op.kind==="commit"&&op.expected===null)
      localOps.push({kind:op.kind,id:op.id,scope:op.scope,result});
    return result;
  });await page.addInitScript(nativeFixture);
  const ready=async()=>{
    await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
    await page.waitForFunction(()=>typeof window.viewerBotAction==="function");
    await page.evaluate(async()=>{
      const rt=await import("/src/bots/runtime.ts");
      for(let i=0;i<200;i++){
        try{await window.viewerBotAction({kind:"index"});return;}catch{}
        await new Promise(r=>setTimeout(r,25));
      }
      throw Error("paired host not ready");
    });
  };
  await ready();
  // Actual desktop form: prefetch while it opens, submit with only the
  // already-issued grant, and release a new unused grant when closed.
  const wait=async test=>{for(let i=0;i<200;i++){if(test())return;await new Promise(r=>setTimeout(r,25));}throw Error("local grant UI timeout");};
  await page.getByLabel("\u4e2a\u4eba Bot",{exact:true}).click();
  const form=page.locator(".bot-panel-create");
  await form.getByLabel("Bot \u540d\u79f0",{exact:true}).fill("UI local grant");
  await wait(()=>localOps.some(op=>op.kind==="prepareCreate"));
  const prepared=localOps.filter(op=>op.kind==="prepareCreate").at(-1);
  const priorCount=localOps.filter(op=>op.kind==="prepareCreate").length;
  await form.getByRole("button",{name:"\u521b\u5efa",exact:true}).click();
  await page.locator('[data-bot-pane="'+prepared.result+'"]').waitFor();
  const localExisting=await storage.run({kind:"read",id:prepared.result});
  assert.equal(localExisting.bot.name,"UI local grant");
  assert.equal(localOps.filter(op=>op.kind==="prepareCreate").length,priorCount,"click must not fetch a second grant");
  assert.ok(localOps.some(op=>op.kind==="commit"&&op.id===prepared.result&&op.scope==="local"));
  // A failed prepare leaves an explicit retry rather than a disabled dead end.
  failPrepare=true;
  await page.evaluate(async()=> (await import("/src/bots/runtime.ts")).openCreateBotPane());
  await form.getByRole("button",{name:"\u91cd\u8bd5\u51c6\u5907",exact:true}).waitFor();
  await form.getByRole("button",{name:"\u91cd\u8bd5\u51c6\u5907",exact:true}).click();
  await wait(()=>localOps.filter(op=>op.kind==="prepareCreate").length>priorCount);
  const cancelledId=localOps.filter(op=>op.kind==="prepareCreate").at(-1).result;
  await form.locator(".bot-header button.bot-icon-btn").click();
  await wait(()=>localOps.some(op=>op.kind==="cancelCreate"&&op.id===cancelledId));
  const rejectedClosed=await page.evaluate(async id=>{
    try{await (await import("/src/bots/runtime.ts")).createBot("Closed UI grant",id);return false;}
    catch{return true;}
  },cancelledId);
  assert.equal(rejectedClosed,true);
  const desktopUI={prefetched:priorCount,submitNoExtra:true,localCreated:true,prepareRetry:true,closedGrantRejected:true};
  const first=await page.evaluate(async()=>{
    const ask=window.viewerBotAction, read=id=>window.nativeBotStore({kind:"read",id});
    const setup=async name=>{
      const request=await ask({kind:"prepare_create"}),action={kind:"create",name,request};
      const id=await ask(action);
      const confirm=await ask(action); // repeat the create before deletion
      const saved=await read(id),{lines,...body}=saved.bot,expected=body.revision++;
      const history={id:crypto.randomUUID(),role:"assistant",text:"Synthetic history that must be deleted"};
      await window.nativeBotStore({kind:"commit",id,expected,body,wake:false,changes:[],append:[history]});
      const rt=await import("/src/bots/runtime.ts");
      rt.select(id);
      for(let i=0;i<200&&rt.bots().find(x=>x.id===id)?.revision!==body.revision;i++)
        await new Promise(r=>setTimeout(r,25));
      await ask({kind:"remove",id,revision:body.revision});
      return {action,id,confirm,deleted:await read(id),historyGone:!(await window.nativeBotStore({kind:"line",id,line:history.id}))};
    };
    const same=await setup("Lifecycle same session"), restart=await setup("Lifecycle restart");
    await new Promise(r=>setTimeout(r,2200)); // exceed only the existing transient same-name lock
    const freshAction={kind:"create",name:same.action.name,request:await ask({kind:"prepare_create"})};
    const fresh=await ask(freshAction),freshBot=await read(fresh);
    await new Promise(r=>setTimeout(r,2200));
    let staleReply,staleError;
    try{staleReply=await ask(same.action);}catch(e){staleError=String(e);}
    return {same,restart,fresh,freshBotName:freshBot.bot.name,staleReply,staleError,recreated:!!(await read(same.id))};
  });
  await ready();
  const after=await page.evaluate(async stale=>{
    let reply,error;
    try{reply=await window.viewerBotAction(stale.action);}catch(e){error=String(e);}
    return {reply,error,recreated:!!(await window.nativeBotStore({kind:"read",id:stale.id}))};
  },first.restart);
  const grants=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),ask=window.viewerBotAction,read=id=>window.nativeBotStore({kind:"read",id});
    const rejected=async fn=>{try{await fn();return false;}catch{return true;}};
    const issue=()=>ask({kind:"prepare_create"});
    const create=(request,name,claim={})=>ask({kind:"create",request,name,...claim});
    let forgedError;
    const forged=await rejected(()=>create(crypto.randomUUID(),"Legacy create without grant").catch(error=>{forgedError=String(error);throw error;}));
    const local=await rt.prepareBotCreate();
    const wrongRemote=await rejected(()=>create(local,"Wrong remote"));
    // Remote cancellation cannot revoke another authorization domain.
    await ask({kind:"cancel_create",request:local,_creationScope:"local"});
    await rt.createBot("Local valid grant",local);
    const remote=await issue();
    const wrongLocal=await rejected(()=>rt.createBot("Wrong local",remote));
    await ask({kind:"cancel_create",request:remote});
    const cancelled=await rejected(()=>create(remote,"Cancelled remote grant"));
    const stale=await issue();
    window.rotateBotCreationScope();
    const wrongSession=await rejected(()=>create(stale,"Old connection grant",{_creationScope:"relay-"+"a".repeat(64)}));
    const current=await issue();
    const claims=await Promise.all([create(current,"New connection grant"),create(current,"New connection grant")]);
    // A committed create whose acknowledgement was lost still confirms its
    // original active Bot, even if the owner has reconnected.
    const lost=await issue();
    const api=window.__TAURI_INTERNALS__,base=api.invoke;
    let drop=true;
    api.invoke=async(cmd,args)=>{
      const result=await base(cmd,args);
      if(drop&&cmd==="personal_bot_store"&&args.op?.kind==="commit"&&args.op.id===lost){
        drop=false;throw Error("synthetic lost acknowledgement");
      }
      return result;
    };
    const lostAck=await rejected(()=>create(lost,"Lost acknowledgement"));
    const persisted=await read(lost);
    api.invoke=base;
    window.rotateBotCreationScope("c");
    const retried=await create(lost,"Lost acknowledgement");
    // A pre-commit failure has not consumed the grant.
    const retry=await issue();
    window.failStoreWrite=true;
    const failedCommit=await rejected(()=>create(retry,"Retry uncommitted grant"));
    window.failStoreWrite=false;
    const afterFailure=await read(retry);
    const retryResult=await create(retry,"Retry uncommitted grant");
    return {forged,forgedError,wrongRemote,localExists:!!(await read(local)),wrongLocal,cancelled,wrongSession,
      claims,current,createdInNewDomain:!!(await read(current)),lostAck,lostPersisted:!!persisted,retried,lost,
      failedCommit,failedBeforeCommit:afterFailure===null,retryResult,retry};
  });
  console.log("CREATE_LIFECYCLE_RECEIPTS "+JSON.stringify({desktopUI,first,after,grants}));
  assert.equal(first.same.confirm,first.same.id);
  assert.equal(first.restart.confirm,first.restart.id);
  assert.equal(first.same.deleted,null);assert.equal(first.restart.deleted,null);
  assert.equal(first.same.historyGone,true);assert.equal(first.restart.historyGone,true);
  assert.notEqual(first.fresh,first.same.id);assert.equal(first.freshBotName,first.same.action.name);
  assert.equal(first.recreated,false,"old create replay must not resurrect an explicitly deleted Bot in the same session");
  assert.equal(after.recreated,false,"old create replay must remain invalid after a renderer restart");
  assert.equal(grants.forged,true);assert.match(grants.forgedError??"",/旧客户端请升级.*网页请刷新/);assert.equal(grants.wrongRemote,true);assert.equal(grants.localExists,true);
  assert.equal(grants.wrongLocal,true);assert.equal(grants.cancelled,true);assert.equal(grants.wrongSession,true);
  assert.deepEqual(grants.claims,[grants.current,grants.current]);assert.equal(grants.createdInNewDomain,true);
  assert.equal(grants.lostAck,true);assert.equal(grants.lostPersisted,true);assert.equal(grants.retried,grants.lost);
  assert.equal(grants.failedCommit,true);assert.equal(grants.failedBeforeCommit,true);assert.equal(grants.retryResult,grants.retry);
  // Keep the native Host renderer local, then connect the real viewer to its
  // ordinary wire actions. Only the advertised create capability changes;
  // index/read/save/send/remove must work independently of that capability.
  const hostPage=await browser.newPage();
  await hostPage.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
  await hostPage.exposeFunction("nativeBotStore",storage.run);
  await hostPage.addInitScript(nativeFixture);
  await hostPage.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
  await hostPage.waitForFunction(()=>typeof window.viewerBotAction==="function");
  await hostPage.evaluate(async()=>{
    for(let i=0;i<200;i++){
      try{await window.viewerBotAction({kind:"index"});return;}catch{}
      await new Promise(r=>setTimeout(r,25));
    }
    throw Error("compatibility host not ready");
  });
  await page.exposeFunction("compatHostAction",action=>hostPage.evaluate(a=>window.viewerBotAction(a),action));
  // Real viewer/runtime over a controllable native Starlink transport.
  // The SQLite-backed mint is real; only the connection transitions and
  // transport delays are synthetic. No network, paid model or user data.
  const targetReceipts=await page.evaluate(async()=>{
    const rt=await import("/src/bots/runtime.ts"),view=await import("/src/bots/viewer.ts"),
      bridge=await import("/src/starlink/bridge.ts"),tabs=await import("/src/starlink/windowTabs.ts");
    rt.setPanel(false);
    const api=window.__TAURI_INTERNALS__,base=api.invoke;
    let status, snapshot, holdSession, releaseIndex;
    const calls=[];
    const scope=target=>"relay-"+(target==="A"?"a":"b").repeat(64);
    api.invoke=async(cmd,args)=>{
      if(cmd==="starlink_status")return status;
      if(cmd==="host_bot_request"){
        const target=status.targetId, kind=args.action.kind;
        calls.push({target,session:args.session,kind});
        if(args.session==="scope-new-wire"||args.session==="scope-legacy"){
          if(args.session==="scope-legacy"&&["prepare_create","cancel_create","create"].includes(kind))
            throw Error("legacy Host must never receive a creation RPC");
          return window.compatHostAction(args.action);
        }
        if(kind==="index"){
          if(args.session===holdSession&&!releaseIndex)return new Promise(resolve=>releaseIndex=()=>resolve([]));
          return [];
        }
        if(kind==="prepare_create")return window.nativeBotStore({kind:"prepareCreate",scope:scope(target)});
        if(kind==="cancel_create")return window.nativeBotStore({kind:"cancelCreate",id:args.action.request,scope:scope(target)});
        throw Error("unexpected controlled viewer action "+kind);
      }
      return base(cmd,args);
    };
    const set=async(target,session,grants)=>{
      status={active:true,state:"connected",targetId:target,server:"synthetic-relay"};
      await bridge.refreshStarlinkStatus();
      snapshot={version:1,window:"main",source:"synthetic-"+target,revision:1,current:null,tabs:[],
        editSession:session,personalBots:2,personalBotIndex:true,...(grants?{personalBotCreateGrants:true}:{})};
      await tabs.initHostWindowTabs({target:()=>status.targetId,read:async()=>snapshot,
        edit:async()=>{},close:async()=>{}});
      view.suspendViewer();
    };
    const result=promise=>promise.then(value=>({value}),error=>({error:String(error)}));
    const waitForHold=async()=>{
      for(let i=0;i<100&&!releaseIndex;i++)await new Promise(r=>setTimeout(r,20));
      if(!releaseIndex)throw Error("controlled index was not held");
    };
    const race=async(fromTarget,fromSession,toTarget,toSession)=>{
      await set(fromTarget,fromSession,true);
      holdSession=fromSession;releaseIndex=undefined;
      const pending=result(rt.prepareBotCreate());
      await waitForHold();
      await set(toTarget,toSession,true);
      await view.refreshDirectory(true);
      const marker=calls.length;
      releaseIndex();holdSession=undefined;
      const receipt=await pending;
      return {receipt,newTargetMints:calls.slice(marker).filter(r=>r.kind==="prepare_create")};
    };
    const switched=await race("A","scope-A","B","scope-B");
    // Same paired target but its edit session was rotated before old refresh
    // completed. The obsolete caller also cannot mint with this new scope.
    const reconnected=await race("B","scope-old","B","scope-reconnect");
    // BFCache/suspension can invalidate a viewer even if its edit token is unchanged.
    const suspended=await race("B","scope-suspend","B","scope-suspend");
    const current=await result(rt.prepareBotCreate());
    if(current.value)await rt.cancelBotCreate(current.value);
    // New viewer + new host: real viewer issuance and commit across the wire.
    // The second renderer uses the same native store fixture used by all
    // existing lifecycle assertions, so its persisted ID is authoritative.
    await set("B","scope-new-wire",true);
    await view.refreshDirectory(true);
    const compatibleId=await rt.prepareBotCreate();
    const created=await rt.createBot("Compatible existing Bot",compatibleId);
    const firstRead=await window.nativeBotStore({kind:"read",id:compatibleId});
    // Only the new capability is absent on this old-host fixture. Ordinary
    // legacy wire shapes intentionally remain unchanged on the actual Host.
    await set("B","scope-legacy",false);
    const legacyIndex=await view.refreshDirectory(true);
    const indexedExisting=view.entries().some(b=>b.id===compatibleId);
    const opened=await view.refresh(compatibleId,()=>true);
    const before=view.detail();
    await view.ask({kind:"save",id:compatibleId,revision:before.revision,
      settings:{name:"Updated existing Bot",remember:false}});
    await view.refresh(compatibleId,()=>true);
    const saved=view.detail();
    const request=crypto.randomUUID(),text="兼容性检查，在吗？";
    const accepted=await view.ask({kind:"send",id:compatibleId,revision:saved.revision,request,text,images:[]});
    let settled;
    for(let i=0;i<200;i++){
      const row=await window.nativeBotStore({kind:"read",id:compatibleId});
      if(row?.bot.lines.some(l=>l.id===request&&l.role==="user"&&l.text===text)&&
         row.bot.lines.some(l=>l.role==="assistant")&&!row.bot.pending&&!row.bot.inbox?.length){settled=row;break;}
      await new Promise(r=>setTimeout(r,25));
    }
    if(!settled)throw Error("legacy existing chat did not settle");
    await view.refresh(compatibleId,()=>true);
    await view.ask({kind:"remove",id:compatibleId,revision:view.detail().revision});
    const deleted=await window.nativeBotStore({kind:"read",id:compatibleId});
    const deletedLine=await window.nativeBotStore({kind:"line",id:compatibleId,line:request});
    const existing={compatibleId,created,name:firstRead?.bot.name,indexedExisting,opened,
      savedName:saved.name,accepted,settled:!!settled,deleted,deletedLine};
    const legacyMarker=calls.length;
    const legacy=await result(rt.prepareBotCreate());
    const legacyDirect=await result(view.ask({kind:"prepare_create"}));
    const legacyCreate=await result(view.ask({kind:"create",name:"must not create",request:crypto.randomUUID()}));
    const legacyMints=calls.slice(legacyMarker).filter(r=>["prepare_create","cancel_create","create"].includes(r.kind));
    // Keep the legacy Host connected for the actual creation form assertion.
    rt.openCreateBotPane();
    return {switched,reconnected,suspended,current,legacy,legacyDirect,legacyCreate,legacyMints,existing,oldHostReadable:legacyIndex&&view.remoteSession()==="scope-legacy",calls};
  });
  console.log("CREATE_TARGET_SCOPE_RECEIPTS "+JSON.stringify(targetReceipts));
  assert.ok(targetReceipts.switched.receipt.error,"A->B must reject the old prepare");
  assert.deepEqual(targetReceipts.switched.newTargetMints,[],"stale A prepare must not mint a valid B grant");
  assert.ok(targetReceipts.reconnected.receipt.error,"same-target obsolete connection must reject");
  assert.deepEqual(targetReceipts.reconnected.newTargetMints,[],"old connection must not mint under the new connection");
  assert.ok(targetReceipts.suspended.receipt.error,"same-token invalidated viewer must reject");
  assert.deepEqual(targetReceipts.suspended.newTargetMints,[],"invalidated viewer generation must not mint");
  assert.ok(targetReceipts.current.value,"current valid scope must still mint");
  assert.equal(targetReceipts.oldHostReadable,true,"old host still exposes normal Bot read/index");
  const existing=targetReceipts.existing;
  assert.equal(existing.created,existing.compatibleId,"new-new viewer create must commit to Host storage");
  assert.equal(existing.name,"Compatible existing Bot");
  assert.equal(existing.indexedExisting,true,"legacy Host must not hide existing Bots");
  assert.equal(existing.opened,existing.compatibleId);
  assert.equal(existing.savedName,"Updated existing Bot");
  assert.equal(existing.accepted,true);assert.equal(existing.settled,true);
  assert.equal(existing.deleted,null);assert.equal(existing.deletedLine,null);
  assert.match(targetReceipts.legacyCreate.error??"",/升级目标机 Nova/);
  assert.match(targetReceipts.legacy.error??"",/升级目标机 Nova/,"old host needs actionable upgrade guidance");
  assert.match(targetReceipts.legacyDirect.error??"",/升级目标机 Nova/,"all viewer creation RPC uses the capability boundary");
  assert.deepEqual(targetReceipts.legacyMints,[],"old host must not receive unsupported prepare RPC");
  await page.getByText(/升级目标机 Nova.*刷新或重新打开网页/).first().waitFor();
  assert.equal(await page.getByRole("button",{name:"重试准备",exact:true}).count(),0,"legacy Host has no misleading retry loop");

  console.log("PASS creation lifecycle: host-issued scoped grant, legacy/stale rejection, cancellation, connection rotation, active replay, no resurrection, committed and uncommitted ACK recovery");
} finally {await browser?.close();storage.close();await server.close();}
