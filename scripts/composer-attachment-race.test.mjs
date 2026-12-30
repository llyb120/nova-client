import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import ts from "typescript";
import { transformSync } from "esbuild";
import { createRoot, createSignal, onCleanup, flush } from "@solidjs/signals";

const sources=Object.fromEntries(["ImageAttachmentStrip","Composer","HomeView"].map(n=>[n,ts.createSourceFile(n+".tsx",readFileSync(new URL("../src/components/"+n+".tsx",import.meta.url),"utf8"),ts.ScriptTarget.Latest,true,ts.ScriptKind.TSX)]));
function functionDecl(file,name){return file.statements.find(n=>ts.isFunctionDeclaration(n)&&n.name?.text===name);}
function local(file,owner,name){
 const body=functionDecl(file,owner).body;
 const stmt=body.statements.find(n=>ts.isVariableStatement(n)&&n.declarationList.declarations.some(d=>d.name.getText(file)===name));
 assert.ok(stmt,"actual "+owner+"."+name+" declaration exists");
 return stmt.getText(file);
}
function compile(source,deps,result){
 const code=transformSync(source,{loader:"tsx",target:"esnext"}).code;
 return new Function(...Object.keys(deps),code+"\nreturn "+result+";")(...Object.values(deps));
}
const image=(name,data="YWJj",mimeType="image/png")=>({name,data,mimeType,size:3});
const deferred=()=>{let resolve,reject;const promise=new Promise((a,b)=>{resolve=a;reject=b});return {promise,resolve,reject};};
const placeholder="附件读取中，请稍候再发送";
const noop=()=>{};
function attachmentController(reader,{readLocal=reader,openDialog=async()=>null,busyMessage}={}){
 const notices=[];let dispose;
 const attach=createRoot(done=>{
  dispose=done;
  const make=compile(functionDecl(sources.ImageAttachmentStrip,"createImageAttachments").getText(sources.ImageAttachmentStrip).replace(/^export /,""),{
   createSignal,onCleanup,onSettled:noop,prewarmAttachmentImages:noop,showToast:m=>notices.push(m),fileToAttachment:reader,
   api:{readLocalAttachment:readLocal},openDialog,isTauriRuntime:()=>true,isStarlinkActive:()=>false,isVirtualFilePath:()=>false,
   MAX_ATTACHMENT_BYTES:20*1024*1024,extractTransferFiles:()=>({files:[],oversized:0,directories:0}),fileName:x=>x,guessMimeType:()=>"image/png",
  },"createImageAttachments");
  return make({busyMessage});
 });
 return {attach,notices,dispose};
}
function composer(attach,{text="request",running=false,queued=[],notices=[]}={}){
 const sent=[],enqueued=[],steered=[];let draft=text,clears=0;
 const deps={
  attach,text:()=>draft,empty:()=>!draft.trim()&&!attach.images().length,backendAvailable:()=>true,threadId:()=>"a",
  rememberPromptHistory:noop,clearInput:()=>{clears++;draft="";attach.clear();},
  shouldQueue:()=>running,enqueuePrompt:(id,text,images)=>enqueued.push({id,text,images}),dropQueuedPromptsMatching:noop,
  state:{currentId:"a"},sendPrompt:(text,images)=>{sent.push({id:"a",text,images});return Promise.resolve()},sendPromptTo:()=>{throw Error("wrong current route")},
  releasePromptQueue:noop,showToast:m=>notices.push(m),ATTACHMENTS_READING_MESSAGE:placeholder,
  isPasteFilePathsShortcut:()=>false,slashSuggestions:()=>[],globalPromptHistory:()=>[],historyOpen:()=>false,slashQuery:()=>null,
  isTouchDevice:()=>false,currentQueuedPrompts:()=>queued,sendQueuedPromptNow:(item,steer)=>steered.push({item,steer}),
 };
 const f=compile([local(sources.Composer,"Composer","submit"),local(sources.Composer,"Composer","onKeyDown")].join("\n"),deps,"{submit,onKeyDown}");
 return {...f,sent,enqueued,steered,notices,draft:()=>draft,clears:()=>clears};
}
const enter=()=>({key:"Enter",shiftKey:false,isComposing:false,ctrlKey:false,metaKey:false,preventDefault(){}});
test("physical pending file read blocks actual Composer click/Enter and snapshots only after settlement",async()=>{
 const read=deferred();const {attach,dispose}=attachmentController(()=>read.promise);
 try{
  const pending=attach.addFiles([{name:"one.png"}]);flush();assert.equal(attach.reading(),true);
  const c=composer(attach);
  c.submit();c.onKeyDown(enter());assert.equal(c.sent.length,0);assert.equal(c.clears(),0);assert.equal(c.draft(),"request");
  read.resolve(image("one.png"));await pending;flush();assert.equal(attach.reading(),false);
  c.submit();flush();assert.deepEqual(c.sent,[{id:"a",text:"request",images:[image("one.png")]}]);assert.equal(c.clears(),1);assert.equal(attach.images().length,0);
 }finally{dispose()}
});
test("actual Composer Enter cannot steer a queued task while attachment-only draft is still reading",async()=>{
 const read=deferred();const {attach,dispose}=attachmentController(()=>read.promise);
 try{
  const pending=attach.addFiles([{name:"later.txt"}]);flush();
  const q={id:"existing",images:[],text:"old queue"};
  const c=composer(attach,{text:"",running:true,queued:[q]});c.onKeyDown(enter());
  assert.deepEqual(c.steered,[]);assert.equal(c.enqueued.length,0);
  read.resolve(image("later.txt","YWJj","text/plain"));await pending;flush();
  c.onKeyDown(enter());assert.deepEqual(c.enqueued,[{id:"a",text:"",images:[image("later.txt","YWJj","text/plain")]}]);assert.deepEqual(c.steered,[]);
 }finally{dispose()}
});
test("switch/reset cancels obsolete reads without blocking new independent scope or adding late data",async()=>{
 const old=deferred(),fresh=deferred();let n=0;const {attach,notices,dispose}=attachmentController(()=>++n===1?old.promise:fresh.promise);
 try{
  const a=attach.addFiles([{name:"old.png"}]);flush();
  // Composer switches via attach.set(newDraft.images); replacing the collection must invalidate its old read.
  attach.set([image("saved-b.txt","eHh4","text/plain")]);flush();
  assert.equal(attach.reading(),false);assert.ok(notices.some(x=>/取消|重新添加/.test(x)));
  const b=attach.addFiles([{name:"new.png"}]);flush();assert.equal(attach.reading(),true);
  old.resolve(image("old.png"));await a;flush();
  assert.equal(attach.reading(),true,"old finally cannot release new pending count");
  assert.deepEqual(attach.images().map(x=>x.name),["saved-b.txt"]);
  fresh.resolve(image("new.png"));await b;flush();assert.equal(attach.reading(),false);
  assert.deepEqual(attach.images().map(x=>x.name),["saved-b.txt","new.png"]);
 }finally{dispose()}
});
test("failed read and cancelled picker unlock gate without adding unexpected files",async()=>{
 const read=deferred(),picker=deferred();const {attach,notices,dispose}=attachmentController(()=>read.promise,{openDialog:()=>picker.promise});
 try{
  const p=attach.addFiles([{name:"bad.png"}]);read.reject(Error("bad read"));await p;flush();
  assert.equal(attach.reading(),false);assert.equal(attach.images().length,0);assert.ok(notices.some(x=>/读取失败/.test(x)));
  const picking=attach.pickFiles();flush();assert.equal(attach.reading(),true);
  picker.resolve(null);await picking;flush();assert.equal(attach.reading(),false);assert.equal(attach.images().length,0);
 }finally{dispose()}
});
test("picker resolved after scope switch cannot attach its files to replacement draft",async()=>{
 const picker=deferred();let reads=0;
 const {attach,dispose}=attachmentController(async()=>{reads++;return image("old.png")},{openDialog:()=>picker.promise});
 try {
  const p=attach.pickFiles();flush();attach.set([image("new.png")]);flush();
  assert.equal(attach.reading(),false);picker.resolve(["old.png"]);await p;flush();
  assert.equal(reads,0);assert.deepEqual(attach.images(),[image("new.png")]);
 }finally{dispose()}
});
test("HomeView actual submit rejects while reading and sends complete Worktree input after settlement",async()=>{
 const gate=deferred();let busy=false,draft="open worktree",starts=[];
 const {attach,notices,dispose}=attachmentController(()=>gate.promise,{busyMessage:()=>busy?"正在发送":null});
 try{
  const pending=attach.addFiles([{name:"file.txt"}]);flush();
  const deps={attach,text:()=>draft,quote:()=>"",terminalTargetId:()=>undefined,simpleMode:()=>false,roam:()=>null,
   editor:null,busy:()=>busy,cwd:()=>"/fixture",peerReady:()=>true,usesPeerModels:()=>false,configAgentKinds:()=>["lyra"],
   worktree:()=>false,worktreeAvailable:()=>true,wtBranchDraft:()=>"",branchQuery:()=>"",setBusy:v=>{busy=v},state:{modelOptions:{}},
   agentKind:()=>"lyra",model:()=>"agy/fixture",mode:()=>"build",ephemeral:()=>false,supportsSessionDelegate:()=>false,
   rememberPromptHistory:noop,startNewSession:async (profile,input)=>{starts.push({profile,input});},setText:v=>{draft=v},setQuote:noop,setSlashStart:noop,setRoam:noop,
   resizeState:{measuredLength:0},textareaRef:undefined,submittingPrompt:false,disposed:false,showToast:m=>notices.push(m),
   ATTACHMENTS_READING_MESSAGE:placeholder,message:async m=>notices.push(m),
  };
  const submit=compile(local(sources.HomeView,"HomeView","submit"),deps,"submit");
  await submit({worktree:true,branch:"fixture",base:"master"});assert.equal(starts.length,0);assert.equal(draft,"open worktree");
  gate.resolve(image("file.txt","YWJj","text/plain"));await pending;flush();
  await submit({worktree:true,branch:"fixture",base:"master"});
  assert.equal(starts.length,1);assert.equal(starts[0].profile.worktree,true);assert.equal(starts[0].profile.branch,"fixture");
  assert.deepEqual(starts[0].input,{text:"open worktree",images:[image("file.txt","YWJj","text/plain")]});
 }finally{dispose()}
});
