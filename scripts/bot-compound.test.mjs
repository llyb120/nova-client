import test from 'node:test';
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { resolveHandoff } from '../src/bots/handoff.ts';
import { buildRouting } from '../src/bots/routing.ts';
import { planCompound, createJournal, reserveChild, settleChild, recoverChildren, boundChild } from '../src/bots/compound.ts';
import { testHostStore } from './bot-store-fixture.mjs';
const make=(id,title,project)=>({id,title,request:id,after:7,linked:true,phase:'running',target:{agentKind:'lyra',model:'model-'+id},project});
const a=make('a','日报表','/data'), b=make('b','导出页','/app');
const raw='日报表：把表头换成中文；导出页：修复按钮对齐。';
const bot=()=>({id:'bot',name:'bot',revision:0,tasks:structuredClone([a,b]),lines:[]});
function plan(text, state=bot()) { return planCompound(state,text,buildRouting(state,text)); }
test('each child receives only its authorized exact human clause; shared edits require an explicit list',()=>{
  const split=plan(raw); assert.deepEqual(split?.map(e=>[e.target,raw.slice(e.start,e.end)]),[['a','把表头换成中文'],['b','修复按钮对齐']]);
  const shared='日报表和导出页都要改，把表头换成中文。';assert.deepEqual(plan(shared)?.map(e=>[e.target,shared.slice(e.start,e.end)]),[['a','把表头换成中文'],['b','把表头换成中文']]);
  const field='请把日报表和导出页的表头都换成中文';assert.deepEqual(plan(field)?.map(e=>[e.target,field.slice(e.start,e.end)]),[['a','表头都换成中文'],['b','表头都换成中文']]);
  for(const bad of ['日报表和导出页分别修复表头吗？','请在日报表里添加导出页的链接','日报表和导出页都要改，把表头换成中文；其实先别执行','日报表：参考导出页；导出页：修改默认值','日报表：把表头换成中文；导出页：修复按钮；另一个项目：也要修']) assert.equal(plan(bad),undefined,bad);
  for(const diff of [{approval:true},{adopted:true},{linked:false},{projectReview:{}}]){const x=bot();Object.assign(x.tasks[1],diff);assert.equal(plan(raw,x),undefined);}
});
test('the actual handoff cannot fall back to provider A when companion B is withdrawn or unknown',()=>{
  for(const text of ['日报表和导出页都要改，把表头换成中文。','请把日报表和未知页的表头都换成中文','日报表：把表头换成中文；未知页：修复按钮']){
    const state=bot();state.tasks[1].linked=false;state.tasks[1].phase='done';
    const route=buildRouting(state,text);assert.equal(planCompound(state,text,route),undefined);
    assert.equal(resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},state,'r',text,undefined,route).action,'chat',text);
  }
});
test('one authorized target cannot absorb a second missing edit target; mentions and constraints remain distinct',()=>{
  const shared=['请修改日报表和导出页，表头换成中文。','请把日报表和导出页的表头换成中文。','两项工作都更新下：日报表，导出页。表头换成中文。'];
  for(const text of shared) {
    assert.deepEqual(plan(text)?.map(e=>[e.target,text.slice(e.start,e.end)]),[['a','表头换成中文'],['b','表头换成中文']],text);
  }
  for(const text of [...shared,'请修改日报表和未知页，表头换成中文。','请把日报表和未知页的表头换成中文。','请把未知页和日报表的表头换成中文。',
    '日报表、未知页需要一起修复表头。','两项工作都更新下：日报表，未知页。表头换成中文。']) {
    const state=bot();state.tasks[1].linked=false;state.tasks[1].phase='done';
    const route=buildRouting(state,text);assert.equal(planCompound(state,text,route),undefined,text);
    const decision=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},state,'r',text,undefined,route);
    assert.equal(decision.action,'chat',text);
  }
  for(const text of ['日报表：修改设置；导出页：不修改按钮。','日报表：修改设置；导出页：无需修改按钮。','日报表：修改设置；导出页：按钮不要修改。','日报表：修改设置；导出页：保留修改记录。']) {
    assert.deepEqual(plan(text)?.map(c=>[c.target,c.disposition,c.when]),[['a','execute-now','now'],['b','keep-unchanged','not-now']],text);
    const state=bot();state.tasks[1].linked=false;state.tasks[1].phase='done';
    const knownHold=plan(text,state);
    assert.deepEqual(knownHold?.map(c=>[c.target,c.disposition]),[['a','execute-now'],['b','keep-unchanged']],text);
    assert.deepEqual(createJournal(state,'root',knownHold,()=>randomUUID()).children.map(c=>c.state),['ready','held']);
  }
  const mixed='日报表：修改设置，不修改按钮；导出页：修复标题，保留原分组。';
  assert.deepEqual(plan(mixed)?.map(e=>[e.target,mixed.slice(e.start,e.end)]),[['a','修改设置，不修改按钮'],['b','修复标题，保留原分组']]);
  for(const text of ['请在日报表里添加导出页的链接','只改日报表，导出页仅作参考，把表头换成中文','只改日报表，导出页不用动，把表头换成中文']) {
    const state=bot();const route=buildRouting(state,text);
    const decision=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},state,'r',text,undefined,route);
    assert.equal(decision.action,'continue',text);assert.equal(decision.threadId,'a',text);
  }
});
test('each literal recipient has independent timing and polarity; only present authorization gets a UUID',()=>{
  for(const text of [
    '日报表：修改按钮；导出页：暂缓修复，不要现在修改。',
    '日报表：修改按钮；导出页：先不改，晚点再修复。',
    '日报表：修改按钮；导出页：修复按钮，先别执行。',
    '日报表：修改按钮；导出页：稍后再修复按钮。',
    '日报表：修改按钮；导出页：过三天再修复按钮。',
    '日报表：修改按钮；导出页：下周修复按钮。',
    '日报表：修改按钮；导出页：修复按钮明天再做。',
  ]) {
    const p=plan(text);
    assert.deepEqual(p?.map(c=>[c.target,c.disposition,c.when]),[['a','execute-now','now'],['b','defer','later']],text);
    let ids=0;
    const j=createJournal(bot(),'root',p,()=>String(++ids));
    assert.deepEqual(j.children.map(c=>c.state),['ready','held']);assert.equal(ids,1);assert.equal(j.children[1].request,undefined);
    assert.equal(text.slice(p[0].start,p[0].end),'修改按钮');
    recoverChildren(j);assert.equal(j.children[1].state,'held');
  }
  for(const text of ['日报表：把移动端标题改成中文；导出页：暂时修复按钮。','日报表：修改按钮，先不要调整字体；导出页：修复表头。']) {
    assert.deepEqual(plan(text)?.map(c=>c.disposition),['execute-now','execute-now'],text);
  }
  const conditioned='日报表：修改按钮；导出页：等日报表完成后再修改。';
  assert.deepEqual(plan(conditioned)?.map(c=>[c.target,c.disposition,c.when]),[['a','execute-now','now'],['b','defer','condition']]);
  const constrained='日报表：修改按钮，不要覆盖原分组；导出页：修复表头，参考日报表。';
  assert.deepEqual(plan(constrained)?.map(c=>[c.target,c.disposition,textPart(constrained,c)]),[['a','execute-now','修改按钮，不要覆盖原分组'],['b','execute-now','修复表头，参考日报表']]);
  for(const text of ['日报表：修改设置；导出页：参考日报表。','日报表：修改设置；导出页：是否修改按钮。','日报表：修改设置；导出页：有机会再修复按钮。','日报表：修改设置；导出页：计划修复按钮。','日报表：要不要修改按钮；导出页：修复表头。','日报表：修改按钮；导出页：修改日报表。','日报表：修改按钮；导出页：不要修改日报表。','日报表：修改按钮；导出页：两个事项都先别修改。','日报表：修改按钮；导出页：不予改为中文。','日报表：修改按钮；未知页：修复表头。']) assert.equal(plan(text),undefined,text);
  const peer=bot();peer.tasks.push({...make('c','设置页','/other'),linked:false,phase:'done'});
  assert.equal(plan('日报表：修改设置页；导出页：修复标题。',peer),undefined);
  function textPart(text,c){return text.slice(c.start,c.end)}
});
test('recipient authorization closes over all its clauses, including approval and generic no-action gates',()=>{
  const cases=[
    ['修复按钮，等我确认','defer','condition'],
    ['修复按钮，但先不要实际动手','defer','later'],
    ['修复按钮，等我批准','defer','condition'],
    ['修复按钮，待用户授权','defer','condition'],
    ['修复按钮，等我通知','defer','condition'],
    ['修复按钮等我确认','defer','condition'],
    ['修复按钮等我发消息','defer','condition'],
    ['修复按钮但要等我发消息','defer','condition'],
    ['修复按钮，等我发消息','defer','condition'],
    ['修复按钮，先别急着实际修改','defer','later'],
    ['修复按钮先不要实际动手','defer','later'],
    ['修复按钮但先别动手','defer','later'],
    ['修复按钮，但是不要执行','keep-unchanged','not-now'],
    ['修复按钮，先不要实际操作这项工作','defer','later'],
    ['修复按钮，但先别真的动手','defer','later'],
    ['修复按钮，先不要实际动代码','defer','later'],
    ['修复按钮，先别操作此事','defer','later'],
    ['把字体改成中文，但不要改字体','keep-unchanged','not-now'],
    ['修改按钮大小，不修改按钮','keep-unchanged','not-now'],
    ['修复按钮，之后还有些事情要说明','clarify','unspecified'],
    ['原样保留','keep-unchanged','not-now'],
  ];
  for(const [body,disposition,when] of cases){
    const text='日报表：修改标题；导出页：'+body+'。';
    const p=plan(text);
    assert.deepEqual(p?.map(c=>[c.target,c.disposition,c.when]),[['a','execute-now','now'],['b',disposition,when]],text);
    let n=0;const j=createJournal(bot(),'root',p,()=>String(++n));
    assert.deepEqual(j.children.map(c=>c.state),['ready','held']);assert.equal(n,1);assert.equal(j.children[1].request,undefined);
    assert.equal(text.slice(p[0].start,p[0].end),'修改标题');
  }
  for(const body of ['修复按钮，不要提交','修复按钮，但不要发布','修复按钮，先不要覆盖原分组','修复按钮，字体不要修改','修复按钮，字体不要动','修复按钮，不修改按钮颜色','修复按钮，参考日报表','修改等待确认按钮','把状态改成待确认','把状态改成等待用户确认','修复按钮不要覆盖原分组','修复按钮，按原方案']){
    const text='日报表：修改标题，不覆盖原分组；导出页：'+body+'。';
    const p=plan(text);
    assert.deepEqual(p?.map(c=>c.disposition),['execute-now','execute-now'],text);
    assert.equal(text.slice(p[1].start,p[1].end),body,text);
  }
  for(const text of ['日报表：修改标题；导出页：修复按钮，等待两个事项都确认后再进行。','日报表：修改标题；导出页：修复按钮，但不要现在修改日报表。','日报表：修改标题；导出页：修复按钮，两个先都别动手。','日报表：修改标题；未知页：修复按钮，等我确认。'])assert.equal(plan(text),undefined,text);
});
test('the original composite human line and joint receipt are not single-worker source context',()=>{
  const state=bot();
  state.lines=[
    {id:'group',role:'user',text:raw,topicTasks:['a','b']},
    {id:'receipt',role:'assistant',text:'两项已追加。',topicTasks:['a','b']},
    {id:'r',role:'user',text:'日报表再调整标题。',topicTask:'a'},
  ];
  const route=buildRouting(state,state.lines.at(-1).text),ref={kind:'task',id:'a',title:'日报表'};
  const leak=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a',context:['修复按钮对齐']}},state,'r',state.lines.at(-1).text,ref,route);
  assert.equal(leak.action,'chat');
  const legitimate=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a',context:[]}},state,'r',state.lines.at(-1).text,ref,route);
  assert.equal(legitimate.action,'continue');assert.equal(legitimate.threadId,'a');
});
test('A acknowledged, B not attempted: restore in a fresh host snapshot, only B can run; replay/competing reservations do not duplicate',async()=>{
 const store=testHostStore();try{
  const x=bot(), request=randomUUID(), children=createJournal(x,request,plan(raw),randomUUID); x.pending=request;x.compound=children;
  const save=async(x,old,append=[])=>{x.revision++;const {lines,...body}=x;await store.run({kind:'commit',id:x.id,expected:old,body,wake:true,changes:[],append});};
  await save(x,null,[{id:request,role:'user',text:raw}]);
  const reload=async()=> (await store.run({kind:'read',id:x.id})).bot;
  let s=await reload();assert.deepEqual(s.compound.children.map(e=>e.state),['ready','ready']);
  const [A,B]=s.compound.children;assert.notEqual(A.request,B.request);assert.notEqual(request,A.request);
  assert.ok(reserveChild(s.compound,A.request));await save(s,s.revision);
  s=await reload();assert.ok(settleChild(s.compound,A.request,'submitted'));await save(s,s.revision);
  s=await reload();recoverChildren(s.compound);assert.deepEqual(s.compound.children.map(e=>e.state),['submitted','ready']);assert.equal(reserveChild(s.compound,A.request),false);
  const stale=await reload();assert.ok(reserveChild(s.compound,B.request));await save(s,s.revision);assert.ok(reserveChild(stale.compound,B.request));await assert.rejects(async()=>save(stale,stale.revision));
  s=await reload();recoverChildren(s.compound);assert.deepEqual(s.compound.children.map(e=>e.state),['submitted','unknown']);assert.equal(reserveChild(s.compound,B.request),false);
  const old=boundChild(s.tasks,B);assert.equal(old?.id,'b');s.tasks[1].project='/new';assert.equal(boundChild(s.tasks,B),undefined);
 }finally{store.close()}
});
