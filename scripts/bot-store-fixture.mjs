// Optional real SQLite backend for the ordinary browser-entry fixture. Pure
// frontend runs still use a transient host test double (never app storage).
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { createInterface } from "node:readline";
export function testHostStore() {
  if(process.env.BOT_STORE_FIXTURE) {
    const proc=spawn(process.env.BOT_STORE_FIXTURE,[],{stdio:["pipe","pipe","inherit"]}), queue=[];
    proc.once("spawn",()=>console.log("BOT storage fixture: compiled native SQLite (no Map fallback)"));
    createInterface({input:proc.stdout}).on("line",line=>{
      const {ok,error}=JSON.parse(line), next=queue.shift(); if (!next) return;
      if(error) next.reject(Error(error)); else next.resolve(ok);
    });
    proc.on("exit",()=>{for(const q of queue.splice(0)) q.reject(Error("test store exited"))});
    return {run:op=>new Promise((resolve,reject)=>{queue.push({resolve,reject});proc.stdin.write(JSON.stringify(op)+"\n")}),close:()=>proc.stdin.end()};
  }
  const bots=new Map(),tickets=new Map();
  const scopeValid=s=>s==="local"||/^relay-[a-f0-9]{64}$/.test(s??"");
  return {close:()=>{},run:op=>{
    const b=bots.get(op.id);
    switch(op.kind){
      case "index":return [...bots.values()].map(b=>({id:b.body.id,name:b.body.name,wake:b.wake}));
      case "prepareCreate":{
        if(!scopeValid(op.scope))throw Error("invalid creation grant");
        for(const [id,t] of tickets)if(t.expiresAt<=Date.now())tickets.delete(id);
        if(tickets.size>=128||[...tickets.values()].filter(t=>t.scope===op.scope).length>=8)throw Error("invalid creation grant");
        const id=randomUUID();tickets.set(id,{scope:op.scope,expiresAt:Date.now()+15*60000});return id;
      }
      case "cancelCreate":if(tickets.get(op.id)?.scope===op.scope)tickets.delete(op.id);return null;
      case "read":return b?structuredClone({bot:{...b.body,lines:b.lines.slice(-32)},total:b.lines.length}):null;
      case "line":return structuredClone(b?.lines.find(l=>l.id===op.line)??null);
      case "page":if(b?.body.revision!==op.revision)throw Error("stale");
        return structuredClone(b.lines.slice(Math.max(0,op.before-32),op.before));
      case "commit":case "remove":if((b?.body.revision??null)!==op.expected)throw Error("stale");
        if(op.kind==="remove"){bots.delete(op.id);return null;}
        if(!b&&(tickets.get(op.id)?.scope!==op.scope||!(tickets.get(op.id)?.expiresAt>Date.now())))throw Error("创建申请已失效，请重新打开新建 Bot 表单；旧客户端请升级，网页请刷新");
        if(b&&op.scope!==undefined)throw Error("stale");
        const lines=[...(b?.lines??[])];
        for(const {seq,row} of op.changes){if(lines[seq]?.id!==row.id)throw Error("stale");lines[seq]=row}
        for(const row of op.append){if(lines.some(l=>l.id===row.id))throw Error("duplicate");lines.push(row)}
        if(!b)tickets.delete(op.id);
        bots.set(op.id,structuredClone({body:op.body,lines,wake:op.wake}));return lines.length;
      default:throw Error("unsupported fixture operation");
    }
  }};
}
