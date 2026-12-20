import { strict as assert } from "node:assert";
import { test } from "node:test";
import { displayHistory, mergeHistoryPage, mergeHistoryTail } from "../src/threadHistoryPaging.ts";

const row = (id,text=String(id)) => ({id,type:"assistant",text,ts:id});
const rows = (from,n) => Array.from({length:n},(_,i)=>row(from+i));
const edge = (before,revision="r1") => ({before,revision});
const range = (before,after,revision="r1",id="t") => displayHistory({id,historyRevision:revision,
  historyBefore:before == null ? null : edge(before,revision),historyAfter:after == null ? null : edge(after,revision)});

test("legacy full view is distinct from exhausted paged history",()=>{
  assert.equal(displayHistory({id:"legacy"}),null);
  assert.deepEqual(range(null,null),{owner:"t",revision:"r1",before:null,after:null});
});
test("live updates keep overlapping prefix and never bridge a historical gap",()=>{
  assert.deepEqual(mergeHistoryTail(rows(100,100),range(99,null),rows(122,96),range(121,null)).items,rows(100,118));
  assert.deepEqual(mergeHistoryTail(rows(10,96),range(9,105),rows(900,96),range(899,null)).items,rows(10,96));
  for (const prior of [range(9,105,"r2"),range(9,105,"r1","other")]) {
    assert.deepEqual(mergeHistoryTail(rows(10,96),prior,rows(900,96),range(899,null)).items,rows(900,96));
  }
});
test("adjacent pages retain the opposite edge, original order, live rows and bound",()=>{
  const view=range(20,116), items=[row(21,"live"),...rows(22,95)];
  const older=mergeHistoryPage(items,view,"before",{items:[...rows(1,20),row(21,"old")]});
  assert.deepEqual(older.history,range(null,116));
  assert.equal(older.items[20].text,"live");
  const newer=mergeHistoryPage(items,view,"after",{items:rows(117,96),historyAfter:edge(212)});
  assert.deepEqual(newer.history,range(20,212));
  assert.equal(newer.items.at(-1).id,212);
  assert.throws(()=>mergeHistoryPage(items,view,"after",{items:rows(117,97)}),/历史已更新/);
  assert.throws(()=>mergeHistoryPage(items,view,"after",{items:rows(117,96),historyAfter:edge(116)}),/历史已更新/);
});
