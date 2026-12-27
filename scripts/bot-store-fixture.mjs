// Optional real SQLite backend for the ordinary browser-entry fixture. Pure
// frontend runs still use a transient host test double (never app storage).
import { spawn } from "node:child_process";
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
  const bots=new Map();
  return {close:()=>{},run:op=>{
    const b=bots.get(op.id);
    switch(op.kind){
      case "index":return [...bots.values()].map(b=>({id:b.body.id,name:b.body.name,wake:b.wake}));
      case "read":return b?structuredClone({bot:{...b.body,lines:b.lines.slice(-32)},total:b.lines.length}):null;
      case "line":return structuredClone(b?.lines.find(l=>l.id===op.line)??null);
      case "page":if(b?.body.revision!==op.revision)throw Error("stale");
        return structuredClone(b.lines.slice(Math.max(0,op.before-32),op.before));
      case "commit":case "remove":if((b?.body.revision??null)!==op.expected)throw Error("stale");
        if(op.kind==="remove"){bots.delete(op.id);return null;}
        const lines=[...(b?.lines??[])];
        for(const {seq,row} of op.changes){if(lines[seq]?.id!==row.id)throw Error("stale");lines[seq]=row}
        for(const row of op.append){if(lines.some(l=>l.id===row.id))throw Error("duplicate");lines.push(row)}
        bots.set(op.id,structuredClone({body:op.body,lines,wake:op.wake}));return lines.length;
      default:throw Error("unsupported fixture operation");
    }
  }};
}
