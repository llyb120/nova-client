import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';
import ts from 'typescript';

// Exercise real public frontend backend checks, not a copied approximation.
const root=fileURLToPath(new URL('../src/', import.meta.url));
const {outputFiles}=await build({stdin:{contents:'export * from "./types"; export { agentLabel } from "./utils"; export { mergeHistoryTail, displayHistory } from "./threadHistoryPaging";',resolveDir:root,loader:'ts'},bundle:true,platform:'node',format:'esm',write:false});
const {ALL_AGENT_KINDS,isSupportedAgentKind,scenesReady,SCENES,agentLabel,mergeHistoryTail,displayHistory}=await import(`data:text/javascript;base64,${Buffer.from(outputFiles[0].contents).toString('base64')}`);
const saved={id:'history',agentKind:'antigravity',model:'old-remote-model',reasoningEffort:'high',acpSessionId:'unknown-owner-old-cid',acpAccountId:'old-account',items:[{type:'assistant',id:1,text:'saved transcript'}]};
const code=ts.createSourceFile('store.ts',readFileSync(new URL('../src/store.ts',import.meta.url),'utf8'),ts.ScriptTarget.Latest,true);
const names=['assertThreadBackend','showThreadSnapshot','ownHistory','ensureModelOptions','agentEnabled','enabledAgentKinds'];
const units=code.statements.filter(node=>ts.isFunctionDeclaration(node)&&names.includes(node.name?.text));
assert.equal(units.length,names.length);
const js=ts.transpileModule(units.map(node=>node.getText(code)).join('\n').replace(/export /g,''),{compilerOptions:{target:ts.ScriptTarget.ES2022,module:ts.ModuleKind.None}}).outputText;
function harness(){
 const state={currentId:saved.id,agentKind:saved.agentKind,threads:[saved],running:{},items:[],history:null,settings:{lyraEnabled:true,antigravityEnabled:true},modelOptions:{lyra:null,antigravity:null}};
 const calls=[];const options={pending:false,configOptions:[{id:'model',options:[{value:'terminal-model',name:'Terminal Model'}]}]};
 const API={getThread:async id=>{calls.push(['getThread',id]);return saved;},getModelOptions:async kind=>{calls.push(['getModelOptions',kind]);return options;}};
 const store=new Function('state','api','ALL_AGENT_KINDS','isSupportedAgentKind','batch','flush','setState','recoverProposedPlan','streamSeqByThread','modelOptionsLoading','setModelOptions','syncLyraConfigDefaultModel','lastUsed','modelChoices','mergeHistoryTail','displayHistory','snapshot','liveUsageByThread',`${js};return {${names.join(',')}};`)(state,API,ALL_AGENT_KINDS,isSupportedAgentKind,fn=>fn(),fn=>fn(),patch=>typeof patch==='function'?patch(state):Object.assign(state,patch),()=>null,new Map(),new Set(),(kind,opts)=>{state.modelOptions[kind]=opts;},()=>{}, {model:()=>'',setModelName:()=>assert.fail('unexpected saved model update')},()=>[],mergeHistoryTail,displayHistory,value=>structuredClone(value),new Map());
 return {state,calls,store,options};
}
test('legacy AGY chat cannot be selected or executed even with a stale enabled setting; history remains original',async()=>{
 const {state,store,calls}=harness();
 assert.equal(isSupportedAgentKind('antigravity'),false);
 assert.deepEqual(ALL_AGENT_KINDS,['lyra']);
 assert.deepEqual(store.enabledAgentKinds(),['lyra']);
 assert.equal(scenesReady(Object.fromEntries(SCENES.map(({key})=>[key,[{agentKind:'antigravity',model:'old'}]]))),false);
 assert.equal(agentLabel('antigravity'),'Antigravity');
 store.showThreadSnapshot(saved,false);
 assert.equal(state.agentKind,'antigravity');assert.equal(state.items,saved.items);assert.equal(state.model,saved.model);
 await assert.rejects(store.assertThreadBackend(saved.id),/旧 Antigravity ACP 会话仅供查阅/);
 assert.deepEqual(calls,[],'retired saved thread rejected before any backend prompt');
});
test('terminal Antigravity model directory still loads via IPC, independently of executable chat kinds',async()=>{
 const {state,store,calls,options}=harness();
 await store.ensureModelOptions('antigravity');
 assert.deepEqual(state.modelOptions.antigravity,options);
 await store.ensureModelOptions('lyra');
 assert.deepEqual(state.modelOptions.lyra,options);
 await store.ensureModelOptions('UNKNOWN');
 assert.deepEqual(calls,[['getModelOptions','antigravity'],['getModelOptions','lyra']]);
});
