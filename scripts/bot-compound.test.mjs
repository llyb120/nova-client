import test from 'node:test';
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { resolveHandoff } from '../src/bots/handoff.ts';
import { buildRouting } from '../src/bots/routing.ts';
import { planCompound, mixedCandidates, confirmMixedPlan, createJournal, reserveChild, settleChild, recoverChildren, boundChild } from '../src/bots/compound.ts';
import { testHostStore } from './bot-store-fixture.mjs';
const make=(id,title,project)=>({id,title,request:id,after:7,linked:true,phase:'running',target:{agentKind:'lyra',model:'model-'+id},project});
const a=make('a','日报表','/data'), b=make('b','导出页','/app');
const raw='日报表：把表头换成中文；导出页：修复按钮对齐。';
const bot=()=>({id:'bot',name:'bot',revision:0,tasks:structuredClone([a,b]),lines:[]});
function plan(text, state=bot()) { return planCompound(state,text,buildRouting(state,text)); }
// The model fixture proposes all clauses immediately, even ones the host
// already identified as conditional. This is a deliberately over-eager brain.
function prove(plan,text){return confirmMixedPlan(plan,text,mixedCandidates(plan,text).map(c=>(
  {recipient:c.recipient,operation:c.operation,source:c.source,authorization:"now",verb:c.frame?.verb||"假动词",object:c.frame?.object||"假宾语"})));}

test('one message can continue owned work and open an independent new matter without guessing its ID',()=>{
  for(const [text,expect] of [
    ['日报表：修改表头；另开一个事项「月度清点」：新增月度汇总。',[['a','修改表头'],['月度清点','新增月度汇总']]],
    ['继续日报表，另外新开一个任务整理月度汇总。',[['a','继续日报表'],['整理月度汇总','整理月度汇总']]],
    ['新增按钮',null],
    ['另开一项任务统计工时；日报表：修复表头。',[['统计工时','统计工时'],['a','修复表头']]],
    ['继续日报表；再开一项独立工作统计工时。',[['a','继续日报表'],['统计工时','统计工时']]],
    ['继续日报表另外新开一个任务整理月度汇总。',[['a','继续日报表'],['整理月度汇总','整理月度汇总']]],
  ]){
    const state=bot(),p=plan(text,state);
    if(!expect){assert.equal(p,undefined);continue;}
    assert.deepEqual(p?.map(c=>[c.newTitle||c.target,text.slice(c.start,c.end)]),expect,text);
    const verified=prove(p,text);
    const j=createJournal(state,'root',verified,randomUUID,{source:text,binding:()=>'/scoped-model'}),c=j.children.find(c=>c.newTitle);
    assert.equal(c.target,c.request);assert.notEqual(c.request,'root');assert.ok(j.rootWitness);
    assert.throws(()=>createJournal(state,'root',p,randomUUID,{source:text,binding:()=>'/scoped-model'}),/授权/);
    assert.throws(()=>createJournal(state,'root',verified,randomUUID),/配置/);
    const other=j.children.find(x=>!x.newTitle);reserveChild(j,other.request);settleChild(j,other.request,'submitted');
    recoverChildren(j);assert.equal(c.state,'ready');reserveChild(j,c.request);recoverChildren(j);assert.equal(c.state,'unknown');
    assert.equal(settleChild(j,c.request,'submitted'),false);assert.equal(reserveChild(j,c.request),false);
  }
  const eng={...bot(),tasks:[make('w','Weekly Review','/weekly')]},txt='Update Weekly Review headers; open a new task "Overview": draft usage notes.';
  assert.deepEqual(plan(txt,eng)?.map(c=>[c.newTitle||c.target,txt.slice(c.start,c.end)]),[['w','Update Weekly Review headers'],['Overview','draft usage notes']]);
  const englishGate='Continue Weekly Review; open a new task: draft monthly report upon manager approval.';
  assert.deepEqual(plan(englishGate,eng)?.map(c=>c.when),['now','condition']);
  for(const text of ['日报表：修改等待页面；另开任务整理审批流程文档。',
    '继续日报表；另开任务整理待审批材料。','Continue Weekly Review; open a new task: draft approval process notes.']){
    const state=text.startsWith('Continue')?eng:bot();
    const p=plan(text,state);assert.deepEqual(p?.map(c=>c.when),['now','now'],text);
    const confirmed=prove(p,text);assert.ok(confirmed.every(c=>c.authority));
  }
  const oldGate='日报表：修改表头须经经理签字；另开任务整理月度汇总。';
  assert.deepEqual(plan(oldGate)?.map(c=>c.when),['condition','now']);
  const gateJournal=createJournal(bot(),'root',prove(plan(oldGate),oldGate),randomUUID,{source:oldGate,binding:()=>'/model'});
  assert.deepEqual(gateJournal.children.map(c=>c.state),['held','ready']);assert.equal(gateJournal.children[0].request,undefined);
  const exact='继续日报表；另开任务整理审批流程文档。',parts=plan(exact),good=mixedCandidates(parts,exact).map(c=>({recipient:c.recipient,operation:c.operation,source:c.source,authorization:"now",...c.frame}));
  assert.deepEqual(confirmMixedPlan(parts,exact,undefined).map(c=>c.when),['now','unspecified']);
  assert.deepEqual(confirmMixedPlan(parts,exact,[good[0],{...good[1],source:'替换原文'}]).map(c=>c.when),['now','unspecified']);
  assert.deepEqual(confirmMixedPlan(parts,exact,[good[0],{...good[1],object:'偷换对象'}]).map(c=>c.when),['now','unspecified']);
  assert.deepEqual(confirmMixedPlan(parts,exact,[good[0],{...good[1],authorization:'condition'}]).map(c=>c.when),['now','condition']);
  assert.deepEqual(confirmMixedPlan(parts,exact,[{...good[0],authorization:'condition'},{...good[1],source:'替换原文'}]).map(c=>c.when),['condition','unspecified']);
  assert.deepEqual(confirmMixedPlan(parts,exact,[{...good[0],source:'错误'},good[1]]).map(c=>c.when),['unspecified','now']);
  // Independently authorized prior work survives a new clause whose
  // object or permission is not settled. No new task ID exists for a hold.
  for(const [text,when] of [
    ['继续日报表，另外新开一个任务整理刚才那个。','unspecified'],
    ['继续日报表，另外新开一个任务整理月报但要等团队点头。','condition'],
    ['继续日报表；另开任务「月报」：假设表头换成中文。','unspecified'],
    ['继续日报表；另开任务整理月报须先经审批。','condition'],
    ['继续日报表；新开一个任务「月报」：整理月报须经团队批准方可启动。','condition'],
    ['继续日报表；新开一个任务「月报」：整理月报仅讨论不派单。','not-now'],
    ['继续日报表；另开任务整理月报经理签字后提交报告。','condition'],
    ['继续日报表，另外新开一个任务汇总之前提过的内容。','unspecified'],
    ['继续日报表，另外新开一个任务整理已完成的。','unspecified'],
    ['继续日报表，另外新开一个任务整理其他。','unspecified'],
    ['继续日报表；另开一个任务统计工时，等客户同意后再做。','condition'],
    ['继续日报表；另外新开一个任务整理上月财报，先不要动手。','not-now'],
    ['继续日报表；另开一个任务：明天再整理会议纪要。','later'],
    ['继续日报表；新开一个任务「新作」：参考导出页。','unspecified'],
  ]){
    const state=bot(),p=plan(text,state);
    assert.deepEqual(p?.map(c=>c.when),['now',when],text);
    const j=createJournal(state,'root',prove(p,text),randomUUID,{source:text,binding:()=>{throw Error("held work must not resolve a profile")}});
    assert.equal(j.children[0].target,'a');assert.equal(j.children[1].state,'held');
    assert.equal(j.children[1].request,undefined);assert.equal(j.children[1].target,'');
    assert.equal(text.slice(j.children[0].start,j.children[0].end),'继续日报表');
  }
  for(const text of [
    '如果我说继续日报表，另外新开一个任务整理月度汇总。',
    '日报表：假如表头换成中文；另开一个任务整理工时。',
    '日报表：假设表头换成中文；另开一个任务整理工时。',
    'Continue that one and start another task to draft a budget.',
    '继续日报表，另一项工作整理月报。',
    '想象一下继续日报表，然后另开一个任务整理周报。',
    'Continue that one and open a new task to draft the finance report.',
    'Keep working on that one and start a separate task to draft a budget.',
    'Fix the bug; open a new task to draft a budget.',
    '继续日报表；新建一个任务整理财报，先别做这两项。',
    'If I say continue Daily Report and open a new task to draft the finance report.',
    '继续日报表；新开一个任务整理工时；两项都等我确认后再做。',
    '继续日报表；另外新开一个任务整理月度汇总；第四个事项也要改。',
    '继续日报表；等我批准后才新建任务统计工时；等两项确认后执行。',
    '继续原来的；另外新开一个任务整理周报。',
    'Continue that task; open a new task to edit notes.',
  ]){
    const state=bot(),route=buildRouting(state,text);assert.equal(plan(text,state),undefined,text);
    const d=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},state,'r',text,undefined,route);
    assert.equal(d.action,'chat',text);
  }
});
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
  const x=bot(), request=randomUUID();x.id=await store.run({kind:"prepareCreate",scope:"local"});
  const children=createJournal(x,request,plan(raw),randomUUID); x.pending=request;x.compound=children;
  const save=async(x,old,append=[])=>{x.revision++;const {lines,...body}=x;await store.run({kind:'commit',id:x.id,expected:old,...(old===null?{scope:"local"}:{}),body,wake:true,changes:[],append});};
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

test('natural separately addressed edit clauses use two exact source spans and never fall back to A when B is unavailable',()=>{
  for(const [text,parts] of [
    ['继续修改日报表，同时修复导出页的按钮。',['继续修改日报表','同时修复导出页的按钮']],
    ['日报表修改表头，导出页修复按钮。',['修改表头','修复按钮']],
  ]) {
    const state=bot();
    const route=buildRouting(state,text);
    assert.deepEqual(planCompound(state,text,route)?.map(c=>[c.target,c.disposition,text.slice(c.start,c.end)]),
      [['a','execute-now',parts[0]],['b','execute-now',parts[1]]],text);
    state.tasks[1].linked=false;state.tasks[1].phase='done';
    const blockedRoute=buildRouting(state,text);
    assert.equal(planCompound(state,text,blockedRoute),undefined);
    for(const ref of [undefined,{kind:'task',id:'a',title:'日报表'}]){
      const decision=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},state,'r',text,ref,blockedRoute);
      assert.equal(decision.action,'chat',text);
    }
  }
});

test('executor-prefixed shared edits cannot silently fall back to one surviving target',()=>{
  const text='用 Lyra 修改日报表和导出页，表头换成中文。';
  const state=bot();state.tasks[1].linked=false;state.tasks[1].phase='done';
  const route=buildRouting(state,text);
  assert.equal(planCompound(state,text,route),undefined,'one executor hint is not an inferred grant to two workers');
  for(const ref of [undefined,{kind:'task',id:'a',title:'日报表'}]){
    const decision=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},state,'r',text,ref,route);
    assert.equal(decision.action,'chat',text);
  }
});

test('possessive results and adjacent clauses name independent recipients without losing exact text',()=>{
  for(const [text,parts] of [
    ['将日报表的表头换成中文，导出页的背景换成深色。',['表头换成中文','背景换成深色']],
    ['请把日报表的表头换成中文，导出页改成深色。',['表头换成中文','改成深色']],
    ['继续修改日报表同时修复导出页的按钮。',['继续修改日报表','同时修复导出页的按钮']],
  ]) {
    const state=bot(), route=buildRouting(state,text);
    assert.deepEqual(planCompound(state,text,route)?.map(c=>[c.target,c.disposition,text.slice(c.start,c.end)]),
      [['a','execute-now',parts[0]],['b','execute-now',parts[1]]],text);
    state.tasks[1].linked=false;state.tasks[1].phase='done';
    const blocked=buildRouting(state,text);
    assert.equal(planCompound(state,text,blocked),undefined);
    for(const ref of [undefined,{kind:'task',id:'a',title:'日报表'}])
      assert.equal(resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},state,'r',text,ref,blocked).action,'chat',text);
  }
});

test('an unrecognized third directive is never absorbed by a natural two-recipient split',()=>{
  for(const text of ['继续修改日报表同时修复导出页的按钮，同时修改未知页。','继续修改日报表同时修复导出页的按钮同时修改未知页。','日报表：修改按钮；导出页：修复表头；未知页：修改名称。']){
    const state=bot(),route=buildRouting(state,text);
    assert.equal(planCompound(state,text,route),undefined,text);
    assert.equal(resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},state,'r',text,undefined,route).action,'chat',text);
  }
});

test('pure named preservation is not consent to edit the previous focus; conflicting exclusivity cannot fall back',()=>{
  for(const text of ['不改导出页','现在只需要保持导出页原样。','仅保留导出页','只改日报表，导出页也修复按钮。']){
    for(const linked of [true,false]){
      const state=bot();state.tasks[1].linked=linked;
      state.lines=[{id:'previous',role:'user',text:'调整日报表',topicTask:'a'}];
      const route=buildRouting(state,text);
      assert.equal(planCompound(state,text,route),undefined,text);
      for(const ref of [undefined,{kind:'task',id:'a',title:'日报表'}])
        assert.equal(resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},state,'r',text,ref,route).action,'chat',text);
    }
  }
});

test('English recipient clauses close over every addressed edit; references are not separate edits',()=>{
  const english=()=>{const x=bot();x.tasks[0].title='Daily Report';x.tasks[1].title='Export Page';return x};
  const decide=(state,text,route)=>resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},state,'r',text,undefined,route);
  for(const [text,parts] of [
    ['Update Daily Report headers, fix Export Page buttons.',['Update Daily Report headers','fix Export Page buttons']],
    ['Continue editing Daily Report and fix the Export Page button.',['Continue editing Daily Report','and fix the Export Page button']],
  ]){
    const x=english();assert.deepEqual(plan(text,x)?.map(c=>[c.target,text.slice(c.start,c.end)]),[['a',parts[0]],['b',parts[1]]],text);
    x.tasks[1].linked=false;assert.equal(plan(text,x),undefined,text);
    assert.equal(decide(x,text,buildRouting(x,text)).action,'chat',text);
  }
  for(const text of ['Set Daily Report header to Chinese and Export Page background to dark.','Use Lyra to update Daily Report and Export Page.']){
    const x=english();const route=buildRouting(x,text);
    const p=plan(text,x);if(p)assert.deepEqual(p.map(c=>[c.target,c.disposition]),[['a','execute-now'],['b','execute-now']],text);
    else assert.equal(decide(x,text,route).action,'chat',text);
    x.tasks[1].linked=false;assert.equal(plan(text,x),undefined,text);assert.equal(decide(x,text,buildRouting(x,text)).action,'chat',text);
  }
  for(const text of ['Do not modify Export Page.','Leave Export Page unchanged.']){
    const x=english();x.lines=[{id:'earlier',role:'user',text:'Update Daily Report',topicTask:'a'}];
    assert.equal(plan(text,x),undefined,text);assert.equal(decide(x,text,buildRouting(x,text)).action,'chat',text);
  }
  for(const text of ['Only update Daily Report headers; leave Export Page unchanged.','Add a link to Export Page in Daily Report.','Fix Daily Report using Export Page as a reference.','Update Daily Report headers.']){
    const x=english();const p=plan(text,x);if(p){assert.deepEqual(p.filter(c=>c.disposition==='execute-now').map(c=>c.target),['a'],text)}
    else {const d=decide(x,text,buildRouting(x,text));assert.equal(d.action,'continue',text);assert.equal(d.threadId,'a',text)}
  }
});

test('literal single positive recipient outranks a stale provider matter and never borrows a worker after unlink',()=>{
  for(const [titles,text] of [
    ...['导出页修复按钮。','导出页修复按钮，谢谢。','导出页修复按钮，保持其他内容不变。','修改导出页按钮，暂时不用提交。','导出页修复按钮，参考日报表。'].map(t=>[['日报表','导出页'],t]),
    ...['Fix Export Page.','Fix Export Page, thanks.','Fix Export Page, keep other content unchanged.','Fix Export Page buttons, do not submit.'].map(t=>[['Daily Report','Export Page'],t])
  ]){
    for(const linked of [true,false]){
      const state=bot();state.tasks.forEach((t,i)=>{t.title=titles[i]});state.tasks[1].linked=linked;
      state.lines=[{id:'old-focus',role:'user',text:'继续第一项',topicTask:'a'}];
      const route=buildRouting(state,text);
      const proposal={handoff:true,packet:{action:'continue',matter_id:'a',cwd:'/wrong-project',prompt:'错误地发给第一项'}};
      const d=resolveHandoff(proposal,state,'r',text,undefined,route);
      if(linked){assert.equal(d.action,'continue',text);assert.equal(d.threadId,'b',text)}
      else assert.equal(d.action,'chat',text);
      const conflict=resolveHandoff(proposal,state,'r',text,{kind:'task',id:'a',title:titles[0]},route);
      assert.equal(conflict.action,'chat',text);
    }
  }
});

test('an independent unidentified second command cannot collapse into the named first worker; a comparison is an answer',()=>{
  const x=bot();x.tasks[0].title='Daily Report';x.tasks[1].title='Export Page';
  for(const text of ['Update Daily Report; fix Unknown Page.','Update Daily Report and fix Unknown Page.','Update Daily Report, fix Unknown Page.']){
    const d=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},x,'r',text,undefined,buildRouting(x,text));
    assert.equal(d.action,'chat',text);
  }
  for(const text of ['继续修改日报表同时修复未知页的按钮。','继续修改日报表，同时修复未知页的按钮。']){
    const state=bot();const d=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},state,'r',text,undefined,buildRouting(state,text));
    assert.equal(d.action,'chat',text);
  }
  for(const [state,text] of [[x,'Update Daily Report headers and footer.'],[bot(),'只改日报表，同时把表头换成中文。']]){
    const d=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},state,'r',text,undefined,buildRouting(state,text));
    assert.equal(d.action,'continue',text);assert.equal(d.threadId,'a',text);
  }
  for(const comparison of ['Compare Daily Report and Export Page, no changes.','Please compare Daily Report and Export Page, no changes.']){
    const answer=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},x,'r',comparison,undefined,buildRouting(x,comparison));
    assert.equal(answer.action,'chat',comparison);assert.equal(answer.needsAnswer,true,JSON.stringify(answer));
  }
  const uncertainTail='导出页修复按钮，稍后还有其他要求。', u=bot(), ud=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},u,'r',uncertainTail,undefined,buildRouting(u,uncertainTail));
  assert(ud.action==="chat"||ud.threadId==="b","unclear tail must not borrow A");
  const zh=bot(),compareZh='对比日报表和导出页的设计差异，不用修改。';
  const zhAnswer=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},zh,'r',compareZh,undefined,buildRouting(zh,compareZh));
  assert.equal(zhAnswer.action,'chat');assert.equal(zhAnswer.needsAnswer,true,JSON.stringify(zhAnswer));
});

test('exclusive literal B field remains the selected work even if B is no longer linked',()=>{
  for(const text of ['只改导出页，把按钮换成深色。','只改导出页的按钮，换成深色。','只改导出页的按钮，保持其他内容不变。']){
    for(const linked of [true,false]){
      const state=bot();state.tasks[1].linked=linked;state.lines=[{id:'old',role:'user',text:'修改日报表',topicTask:'a'}];
      const route=buildRouting(state,text),result=resolveHandoff({handoff:true,packet:{action:'continue',matter_id:'a'}},state,'r',text,undefined,route);
      if(linked){assert(result.action==='chat'||result.threadId==='b',text);if(text.includes('换成深色'))assert.equal(result.threadId,'b',text)}
      else assert.equal(result.action,'chat',text);
    }
  }
});

test("scoped compound history refuses malformed/foreign/unretained bindings and never guesses an old composite root",async()=>{
 const {focusContext,compoundRequestSource,createCompoundRequestSource,focusContextWithHistory}=await import("../src/bots/conversation.ts");
 const {priorMatterContext}=await import("../src/bots/matterContext.ts");
 const {snapshot,earlier}=await import("../src/bots/exchange.ts");
 const state=bot(),root="original",requestA="child-a",requestB="child-b";
 const spans=plan(raw,state);
 state.lines=[{id:"a",role:"user",text:"日报表最初要求"},{id:"b",role:"user",text:"导出页最初要求"},
   {id:root,role:"user",text:raw,topicTasks:["a","b"],at:12,
    replyTo:{kind:"message",role:"assistant",task:"b",id:"private-quote",snippet:"只属于导出页的引用"}}];
 for(const [i,t] of state.tasks.entries()){
   const child=spans[i],request=i?requestB:requestA;
   t.phase="done";t.priorRequests=[t.request];t.request=request;
   t.compoundSources=[createCompoundRequestSource
     ? createCompoundRequestSource(t,request,state.lines[2],child.start,child.end)
     : {root,request,task:t.id,matter:t.id,start:child.start,end:child.end,text:raw.slice(child.start,child.end),at:12}];
 }
 const aPart=raw.slice(spans[0].start,spans[0].end),bPart=raw.slice(spans[1].start,spans[1].end);
 const context=(x,task,visible=x.lines)=>priorMatterContext(x.tasks,task,async id=>x.lines.find(l=>l.id===id),visible);
 const aOnly=(x)=>focusContext(x,x.tasks[0]).recentRequests.join("\n");
 const normal=await context(state,state.tasks[0],[]);
 assert(normal.includes(aPart));assert(!normal.includes(bPart)&&!normal.includes("只属于导出页的引用"));
 assert(aOnly(state).includes(aPart)&&!aOnly(state).includes(bPart));
 assert(!JSON.stringify(snapshot([state],state.id)).includes("compoundSources"));
 assert(!JSON.stringify(earlier(state,"history",3)).includes("compoundSources"));
 for(const tamper of [
   x=>delete x.tasks[0].compoundSources,
   x=>x.tasks[0].compoundSources[0].task="b",
   x=>x.tasks[0].compoundSources[0].matter="b",
   x=>x.tasks[0].compoundSources[0].start++,
   x=>x.tasks[0].compoundSources[0].root="another-bot-message",
   x=>x.tasks[0].compoundSources.push({...x.tasks[0].compoundSources[0]}),
   x=>x.lines[2].topicTasks=["b"],
   x=>x.lines[2].text=x.lines[2].text.replace(aPart,"修改其他内容"),
 ]){
   const bad=structuredClone(state);tamper(bad);
   const restored=await context(bad,bad.tasks[0],[]);
   assert(!restored.includes(aPart)&&!restored.includes(bPart),restored);
 }
 const foreign=structuredClone(state);foreign.tasks[1].priorRequests.push(requestA);
 assert(!aOnly(foreign).includes(aPart));assert(!(await context(foreign,foreign.tasks[0])).includes(aPart));
 const outOfHistory=structuredClone(state.tasks[0]);outOfHistory.request="newer";outOfHistory.priorRequests=["a"];
 assert.equal(compoundRequestSource(outOfHistory,requestA),undefined);
 const legacy=structuredClone(state);legacy.tasks[0].request=root;delete legacy.tasks[0].compoundSources;
 assert(!aOnly(legacy).includes(raw));assert(!(await context(legacy,legacy.tasks[0])).includes(raw));
 // The stored per-recipient witness does not use a sibling's private
 // quote/semantic role and no extra user-message row is synthesized.
 const old=structuredClone(state);old.lines=old.lines.slice(0,2);
 assert(!aOnly(old).includes(aPart),"without a verified original row, archived focus must not trust its copy");
 assert(!aOnly(old).includes(bPart));
 const reads=[];
 const history=await focusContextWithHistory(old,old.tasks[0],undefined,async id=>{reads.push(id);return state.lines.find(l=>l.id===id)});
 assert(history.recentRequests.includes(aPart)&&!history.recentRequests.includes(bPart));
 assert.deepEqual(reads,[root]);
 assert(!(await context(old,old.tasks[0],[])).includes(aPart),"unavailable raw archive is not guessed when constructing a new worker's history");
});


function integrityState(makeSource) {
 const state=bot(),root="integrity-root",parts=plan(raw,state);
 state.lines=[{id:"a",role:"user",text:"日报表旧要求"},{id:"b",role:"user",text:"导出页旧要求"},
   {id:root,role:"user",text:raw,topicTasks:["a","b"],at:123}];
 for(const [i,t] of state.tasks.entries()){
   const p=parts[i],request="child-"+t.id;t.phase="done";t.priorRequests=[t.request];t.request=request;
   t.compoundSources=[makeSource?makeSource(t,request,state.lines[2],p.start,p.end):
     {root,request,task:t.id,matter:t.id,start:p.start,end:p.end,text:raw.slice(p.start,p.end),at:123}];
 }
 return state;
}
test("same-root sibling span substitution cannot pass the original host claim binding",async()=>{
 const {focusContext,createCompoundRequestSource}=await import("../src/bots/conversation.ts");
 const {priorMatterContext}=await import("../src/bots/matterContext.ts");
 const state=integrityState(createCompoundRequestSource),a=state.tasks[0],b=state.tasks[1],own=a.compoundSources[0],sibling=b.compoundSources[0];
 const normal=focusContext(state,a).recentRequests;
 assert(normal.includes(own.text)&&!normal.includes(sibling.text));
 Object.assign(own,{start:sibling.start,end:sibling.end,text:sibling.text});
 const text=focusContext(state,a).recentRequests.join("\n");
 const prior=await priorMatterContext(state.tasks,a,async id=>state.lines.find(l=>l.id===id),state.lines);
 assert(!text.includes(sibling.text)&&!prior.includes(sibling.text),JSON.stringify({text,prior}));
 // A broken explicit child binding cannot evade verification by falling
 // back to an ordinary line whose ID happens to equal the native child ID.
 state.lines.push({id:a.request,role:"user",text:"错误的同编号消息",topicTask:a.id});
 const wrong=focusContext(state,a).recentRequests.join("\n");
 const wrongPrior=await priorMatterContext(state.tasks,a,async id=>state.lines.find(l=>l.id===id),state.lines);
 assert(!wrong.includes("错误的同编号消息")&&!wrongPrior.includes("错误的同编号消息"));

});
test("archived focus does not trust an absent root or altered original under the old claimed span",async()=>{
 const {focusContext,createCompoundRequestSource,focusContextWithHistory}=await import("../src/bots/conversation.ts");
 const {priorMatterContext}=await import("../src/bots/matterContext.ts");
 const normal=integrityState(createCompoundRequestSource),root=normal.lines[2],oldPart=normal.tasks[0].compoundSources[0].text;
 const missing=structuredClone(normal);missing.lines=missing.lines.slice(0,2);
 const noRoot=focusContext(missing,missing.tasks[0]);
 assert(!noRoot.recentRequests.includes(oldPart),"copied text from an unavailable original entered focus");
 const readFocus=async (x,lookup)=>focusContextWithHistory(x,x.tasks[0],undefined,lookup);
 const reads=[];
 const verified=await readFocus(missing,async id=>{reads.push(id);return id===root.id?root:undefined});
 assert(verified.recentRequests.includes(oldPart));assert.deepEqual(reads,[root.id]);
 const deleted=await readFocus(missing,async()=>undefined);assert(!deleted.recentRequests.includes(oldPart));
 const badRoot={...root,text:root.text+"另有新限制。"};
 const altered=await readFocus(missing,async()=>badRoot);assert(!altered.recentRequests.includes(oldPart));
 assert(!(await priorMatterContext(missing.tasks,missing.tasks[0],async id=>id===root.id?badRoot:missing.lines.find(l=>l.id===id),[])).includes(oldPart));
 const tampered=structuredClone(missing);tampered.tasks[0].compoundSources[0].root="nonexistent-root";
 const bogus=await readFocus(tampered,async()=>undefined);assert(!bogus.recentRequests.includes(oldPart));
});
