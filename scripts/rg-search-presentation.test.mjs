import {test} from 'node:test';
import assert from 'node:assert/strict';
import {emptyRipgrepPresentation} from '../src/rgSearchPresentation.ts';
import {processSummary,processLiveLines} from '../src/processDisplay.ts';

function receipt(command, args={}){
  const item={type:'tool',id:1,ts:0,kind:'execute',toolCallId:'actual-bash',title:command,status:'failed',
    rawInput:{command},rawOutput:{exitCode:1,isError:true,executionStartedAt:1000,executionEndedAt:1538,durationMs:538},
    content:[{type:'content',content:{type:'text',text:'Command exited with code 1'}}],locations:[]};
  return {...item,...args};
}
test('recognizes ordinary standalone files and text searches without rewriting receipt',()=>{
  const examples=[
    ["rg --files -uu docs/reference -g '20261211.md' -g '业务Wiki.md' -g 'bizwiki-handoff.html' -g 'process notes.md'",'files'],
    ["rg.exe --files -uuu 'C:\\项目资料\\docs' --glob '*.md'",'files'],
    ["rg -n -F '中文' src/docs",'content'],
    ["rg -in '^(foo|bar)$' docs",'content'],
    ['rg -n "ordinary phrase" docs','content'],
    ["rg --regexp='foo' docs",undefined], // attached quotes: deliberately conservative
    ["rg --regexp 'foo' docs",'content'],
    ["rg -l 'foo' docs",'files'],
    ["rg -m 1 'foo' docs",'content'],
    ["rg -m1 'foo' docs",'content'],
    ["rg --max-count=2 'foo' docs",'content'],
    ["rg -- 'pattern' docs",'content'],
  ];
  for(const [command,expected] of examples){
    const value=receipt(command);const original=structuredClone(value);
    assert.equal(emptyRipgrepPresentation(value),expected,command);
    assert.deepEqual(value,original);
    assert.equal(emptyRipgrepPresentation(JSON.parse(JSON.stringify(value))),expected);
  }
  const ctf=receipt("rg -n 'foo' docs");
  ctf.rawOutput.ctfSections=[[0,1,0,0]];
  assert.equal(emptyRipgrepPresentation(ctf),'content');
});
test('never normalizes compound commands, predicates, unknown switches or custom exit',()=>{
  for(const command of [
    'exit 1','false','grep foo .','rg','rg -q foo docs','rg --quiet foo docs','rg -nq foo docs',
    'rg --files .; exit 1','rg foo . && false','rg foo . || exit 1','rg foo . | grep bar',
    'rg foo . > /tmp/result','rg --files . 2>/dev/null','cd docs; rg foo .','bash -c "rg foo ."',
    'rg --pre script.sh foo .','rg --no-messages foo .','rg --hostname-bin path foo .','rg --search-zip foo .',
    'rg --max-count 0 foo .','rg --max-count=0 foo .','rg -m 0 foo .','rg -m 00 foo .','rg -m0 foo .','rg -m00 foo .',
    'rg --max-count=00 foo .','rg --max-count -0 foo .','rg -m +0 foo .',
    'rg -e --quiet docs','rg foo *','rg foo $(echo docs)','rg "$MATCH" docs','rg foo `echo docs`',
    'rg foo\\\nexit 1','rg foo . # comment','rg foo .\nexit 1','rg --files "quoted\\" .',
    'rg foo .;','"rg" foo .','rg -h foo .','not-rg foo .'
  ])assert.equal(emptyRipgrepPresentation(receipt(command)),undefined,command);
});
test('requires complete native raw receipt, exact empty output and unambiguous status',()=>{
  const make=()=>receipt("rg -n 'foo' docs");
  const reject=fn=>{const value=make();fn(value);assert.equal(emptyRipgrepPresentation(value),undefined);};
  reject(x=>x.status='completed');reject(x=>x.status='in_progress');reject(x=>x.kind='other');
  reject(x=>x.title='rg -n');reject(x=>delete x.rawInput);reject(x=>x.rawInput._when={exitCode:0});
  reject(x=>x.rawOutput.exitCode=2);reject(x=>x.rawOutput.exitCode=0);reject(x=>x.rawOutput.exitCode='1');
  reject(x=>x.rawOutput.isError=false);reject(x=>delete x.rawOutput.executionStartedAt);
  reject(x=>x.rawOutput.executionEndedAt=0);reject(x=>x.rawOutput.error={message:'failure'});
  reject(x=>x.rawOutput.ctfSections=[[0,0,0,0],[0,1,0,0]]);
  reject(x=>x.rawOutput.ctfSections=[[0,1,0,1]]);
  reject(x=>x.rawOutput.terminalContractOutputTruncated=true);
  reject(x=>x.rawOutput.jobId=19);reject(x=>x.rawOutput.result='stderr');
  reject(x=>x.content[0].content.text='rg: docs: access denied\nCommand exited with code 1');
  reject(x=>x.content[0].content.text='\nCommand exited with code 1');
  reject(x=>x.content[0].content.text='Command exited with code 1\n');
  reject(x=>x.content[0].content.text='foo\nCommand exited with code 1');
  reject(x=>x.content.push({type:'content',content:{type:'text',text:'diagnostic'}}));
  reject(x=>x.locations.push({path:'docs/reference'}));
});

test('live/folded process summaries distinguish a real failure from a neutral search',()=>{
  const empty=receipt("rg --files docs -g 'missing.md'");const failed=receipt('exit 1');
  assert.equal(processSummary([empty]),'执行命令 ×1（未找到匹配文件）');
  assert.equal(processSummary([empty,failed]),'执行命令 ×2（1 项失败、未找到匹配文件）');
  assert.deepEqual(processLiveLines([empty,failed]),["未找到匹配文件 · rg --files docs -g 'missing.md'","失败 · exit 1"]);
  assert.equal(empty.status,'failed'); assert.equal(failed.status,'failed');
});
