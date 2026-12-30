// Isolated HtmlTranscript regression/performance harness; never connects to the user's browser.
// node scripts/html-transcript.test.mjs --output=/tmp/transcript-baseline
// node scripts/html-transcript.test.mjs --build-only
// --only=deferred,inline-search runs named top-level scenario prefixes (reported as partial coverage).
// --only=scroll-hotpath [--revision=HEAD] profiles frozen git source or the current worktree.
// CPU/trace and text-coverage replays are separate; structural failures are saved, not hidden by timing gates.
// TEST_BROWSER overrides Chromium; TEST_NODE_MODULES supports a sibling worktree.
// Screenshots are review artifacts for content/anchors, not pixel-equality tests.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { access, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { constants } from 'node:fs';
import { createServer } from 'node:http';
import { createHash } from 'node:crypto';
import { tmpdir, homedir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { execFileSync, spawnSync } from 'node:child_process';
import { installScrollProbe, scrollHotpath } from './transcript-scroll-perf.mjs';

const root = fileURLToPath(new URL('../', import.meta.url));
const args = process.argv.slice(2);
assert.ok(args.every(arg => arg === '--build-only' || arg === '--solid-dev' || /^(--output|--only|--revision)=.+$/.test(arg)), 'Options: --build-only --solid-dev --output=PATH --only=PREFIX,... --revision=HEAD');
const selectedChecks = args.find(arg => arg.startsWith('--only='))?.slice('--only='.length).split(',') ?? [];
const buildOnly = args.includes('--build-only');
const outputArg = args.find(arg => arg.startsWith('--output='))?.slice('--output='.length);
const output = outputArg ? path.resolve(outputArg) : await mkdtemp(path.join(tmpdir(), 'html-transcript-'));
await mkdir(output, { recursive: true });
const revision = args.find(arg => arg.startsWith('--revision='))?.slice('--revision='.length);
let sourceRoot = root;
const sourceCommit = execFileSync('git', ['rev-parse', '--verify', `${revision || 'HEAD'}^{commit}`], { cwd: root, encoding: 'utf8' }).trim();
if (revision) {
  sourceRoot = await mkdtemp(path.join(tmpdir(), 'transcript-revision-'));
  // Read-only git archive: never stash, checkout, or rewrite the working tree.
  const archive = execFileSync('git', ['archive', '--format=tar', sourceCommit, 'src'], { cwd: root, maxBuffer: 64 * 1024 * 1024 });
  // -f - : Windows bsdtar otherwise reads from \\.\tape0 instead of stdin.
  execFileSync('tar', ['-x', '-f', '-', '-C', sourceRoot], { input: archive });
}
const source = { commit: sourceCommit, revision: revision || null, worktree: !revision };
let deps;
for (const candidate of [process.env.TEST_NODE_MODULES, path.join(root, 'node_modules'), path.resolve(root, '../nova-client/node_modules')].filter(Boolean)) {
  try { await access(path.join(candidate, 'esbuild/package.json')); deps = path.resolve(candidate); break; } catch {}
}
assert.ok(deps, 'Missing dependencies: set TEST_NODE_MODULES to an existing node_modules directory');
const require = createRequire(path.join(deps, '__transcript_test__.cjs'));
const { build } = require('esbuild');
const { transformAsync } = require('@babel/core');
const solidPlugin = require('@solidjs/babel-plugin');
const solidDev = process.argv.includes('--solid-dev');
const { chromium } = require('playwright-core');
const limits = { rows: 80, elements: 3000, frameP95Ms: 50, frameMaxMs: 250, anchorPx: 4 };

async function executable() {
  if (process.env.TEST_BROWSER) {
    await access(process.env.TEST_BROWSER, constants.X_OK);
    return process.env.TEST_BROWSER;
  }
  const candidates = [chromium.executablePath(), '/usr/bin/chromium', '/usr/bin/chromium-browser', '/opt/google/chrome/chrome', '/opt/microsoft/msedge/msedge',
    'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', 'C:/Program Files/Google/Chrome/Application/chrome.exe'];
  const cache = process.env.PLAYWRIGHT_BROWSERS_PATH || path.join(homedir(), '.cache/ms-playwright');
  for (const entry of (await readdir(cache).catch(() => [])).filter(name => /^chromium_headless_shell-\d+$/.test(name)).sort().reverse()) {
    candidates.push(path.join(cache, entry, 'chrome-headless-shell-linux64/chrome-headless-shell'));
  }
  for (const candidate of candidates) {
    try { await access(candidate, constants.X_OK); return candidate; } catch {}
  }
  throw Error('No Chromium found; set TEST_BROWSER (no browser is installed automatically)');
}

function fixture() {
  return `
import { render } from '@solidjs/web';
import { createSignal, createEffect } from 'solid-js';
import { HtmlTranscript as Transcript } from './src/components/HtmlTranscript';
import { state, setState, toggleExpanded } from './src/store';
import { selectedChatText } from './src/chatSelection';
import { resolveUserScrollStick } from './src/scrollStick';
import './src/app.css';
const [session, setSession] = createSignal({id:'empty',groups:[],running:false,loading:false});
let handle, serial=0, stream, streamTicks=0, reads=new Set();
let loadCalls=[], pendingLoads=new Map(), hydrationCount=0, hydrationLarge=false, captureFrames=0, paintedFrames=[], previews=[];
window.addEventListener('nova:preview-file',event=>previews.push(event.detail));
// Mirror ChatView's parent contract, reusing its direction helper. This is not a full App/Tauri fixture.
let stickToBottom=true,lastScrollTop=0,scrollQueued=false,parentPins=0,parentUserScrolls=0;
const cancelBottomFollow=()=>{stickToBottom=false;};
const pinBottom=()=>{if(stickToBottom&&handle){parentPins++;handle.scrollToBottom();lastScrollTop=handle.scrollTop();}};
const scheduleBottomPin=()=>{if(scrollQueued)return;scrollQueued=true;queueMicrotask(()=>{scrollQueued=false;pinBottom();});};
const enableBottomFollow=()=>{stickToBottom=true;scheduleBottomPin();};
const onScroll=(top,max,user)=>{window.__scrollProbe?.notifyScroll(user);if(user){parentUserScrolls++;stickToBottom=resolveUserScrollStick(lastScrollTop,top,max);}lastScrollTop=top;};
let phaseStart=performance.now(), lastFrame=phaseStart, gaps=[], longTasks=[], peakRows=0, peakElements=0;
const host=()=>document.getElementById('fixture');
const dom=()=>({rows:host()?.querySelectorAll('.html-transcript-row[data-group-index]').length||0,
  elements:host()?.querySelectorAll('*').length||0});
const sampleDom=()=>{const d=dom(); peakRows=Math.max(peakRows,d.rows);peakElements=Math.max(peakElements,d.elements);return d;};
const reset=()=>{phaseStart=performance.now();lastFrame=phaseStart;gaps=[];longTasks=[];peakRows=peakElements=0;};
function frame(){const now=performance.now();gaps.push(now-lastFrame);lastFrame=now;requestAnimationFrame(frame);
  if(captureFrames>0){captureFrames--;setTimeout(()=>{
    const visible=[...host().querySelectorAll('[data-group-index]')].filter(row=>{const r=row.getBoundingClientRect(),b=host().getBoundingClientRect();return r.bottom>b.top&&r.top<b.bottom;}).map(row=>Number(row.dataset.groupIndex));
    paintedFrames.push({visible,top:handle?.scrollTop(),max:handle?.maxScrollTop()});
  },0);}
}
window.__scrollProbe?.ignore(frame);
requestAnimationFrame(frame);
if(PerformanceObserver.supportedEntryTypes.includes('longtask'))new PerformanceObserver(list=>{
  longTasks.push(...list.getEntries().filter(e=>e.startTime>=phaseStart).map(e=>e.duration));
}).observe({entryTypes:['longtask']});
const nextFrame=()=>new Promise(resolve=>requestAnimationFrame(resolve));
const stop=()=>{clearInterval(stream);stream=undefined;};
function group(i, prefix='round'){
  const text='answer-'+i+' **bold** 中文 😀 needle-'+i+'-target\\n\\n'+
    Array.from({length:8},(_,j)=>'Paragraph '+j+' '+('readable content '+i+' ').repeat(12)).join('\\n\\n')+
    '\\n\\n- first item\\n- second item\\n\\n~~~js\\nconst round = '+i+';\\n~~~\\n\\nanswer-end-'+i;
  return {user:{type:'user',id:i*3+1,ts:0,text:prefix+'-'+i},
    body:[{type:'assistant',id:i*3+2,ts:0,get text(){reads.add(i);return text;}}],
    turn:{type:'turn',id:i*3+3,ts:0,durationMs:1000,stopReason:'end'}};
}
function replace(groups,kind='session',loading=false){
  stop();streamTicks=0;reads.clear();reset();
  // openThread clears expansion before committing a new snapshot; do not invent transcript ownership.
  for(const key of Object.keys(state.expanded))toggleExpanded(key,false);
  const id=kind+'-'+ ++serial;
  setState(s => { s.currentId = id; });
  setSession({id,groups,running:false,loading});
  enableBottomFollow();
}
const text=()=>host()?.innerText||'';
const anchor=()=>{
  const bounds=document.querySelector('.html-transcript').getBoundingClientRect();
  const rows=[...host().querySelectorAll('.html-transcript-row[data-group-index]')];
  const row=rows.find(el=>{const r=el.getBoundingClientRect();return r.bottom>bounds.top+32&&r.top<bounds.bottom;});
  return row?{index:Number(row.dataset.groupIndex),offset:row.getBoundingClientRect().top-bounds.top}:null;
};
function loadItems(ids){
  loadCalls.push([...ids]);const id=session().id;
  if(pendingLoads.has(id))return pendingLoads.get(id).promise;
  let resolve,reject;
  const promise=new Promise((done,fail)=>{resolve=done;reject=fail;});
  const deferred=new Set(session().groups.flatMap(g=>g.body.filter(item=>item.deferred).map(item=>item.id)));
  pendingLoads.set(id,{promise,release(){
    if(session().id===id){hydrationCount++;setSession(s=>({...s,groups:s.groups.map(g=>g.body.some(item=>deferred.has(item.id))?{...g,body:g.body.map(item=>deferred.has(item.id)?{...item,deferred:false,
      ...(item.type==='tool'?{content:[{type:'content',content:{type:'text',text:'hydrated tool payload deferred-tool-target'}}]}:{text:hydrationLarge?('hydrated **large** thought paragraph\\n\\n').repeat(500):'hydrated **deferred** thought target'})}:item)}:g)}));}
    pendingLoads.delete(id);resolve();
  },reject(reason='simulated history load failure'){
    pendingLoads.delete(id);reject(new Error(reason));
  },noop(){
    pendingLoads.delete(id);resolve();
  }});return promise;
}
window.test={
  advisorGroup(group){setSession({id:'advisor-display',groups:[group],running:!group.turn,loading:false});},
  // Presentation fixture mirrors the actual same-ID assistant upsert and
  // serialized thread reload. It never connects to real IPC or a provider.
  printedTool(items, running=false) {
    const g={user:{type:'user',id:910,ts:0,text:'继续核实尚未完成的本地任务。'},body:items,
      ...(running?{}:{turn:{type:'turn',id:919,ts:0,durationMs:1100,stopReason:'end_turn'}})};
    replace([g],'printed-tool');
    if(running)setSession(s=>({...s,running:true}));
  },
  printedUpsert(item) {
    setSession(s=>({...s,groups:s.groups.map(g=>({...g,
      body:g.body.map(old=>old.id===item.id?item:old)}))}));
  },
  printedAppend(item) {
    setSession(s=>({...s,groups:s.groups.map(g=>({...g,body:[...g.body,item]}))}));
  },
  printedFinish(reason='end_turn') {
    setSession(s=>({...s,running:false,groups:s.groups.map(g=>({...g,
      turn:{type:'turn',id:919,ts:0,durationMs:1100,stopReason:reason}}))}));
  },
  load(count){replace(Array.from({length:count},(_,i)=>group(i)));},
  position(){return {top:handle.scrollTop(),max:handle.maxScrollTop()};},
  scrollTop(){return handle.scrollTop();},
  async prepareScroll(kind){
    if(kind==='markdown')this.largeMarkdown();
    else if(kind==='dense')replace(Array.from({length:2000},(_,i)=>({body:[{type:'assistant',id:i+1,ts:0,text:'short-message-'+i}]})),'dense-scroll');
    else this.load(2000);
    for(let i=0;i<12;i++)await nextFrame();
    this.jump(kind==='markdown'?0:kind==='dense'?100:750);
    for(let i=0;i<12;i++)await nextFrame();
    if(kind==='markdown')this.scroll(20000);
    let previous='',stable=0;
    for(let i=0;i<120&&stable<8;i++){
      await nextFrame();
      const current=JSON.stringify(this.position());stable=current===previous?stable+1:0;previous=current;
    }
    if(stable<8)throw Error('Scroll geometry did not converge before '+kind);
  },
  scrollAnchor(){return anchor();},
  scrollCoverage(){
    const position=this.position();
    const root=host().querySelector('.html-transcript'),bounds=root.getBoundingClientRect();
    let visibleText=0,example='',visibleRows=0;
    const rowRects=[],emptyChunks=[];
    const space=root.querySelector('.html-transcript-space');
    if(getComputedStyle(space).visibility==='hidden')return {...position,visibleText,visibleRows,example};
    for(const row of root.querySelectorAll('.html-transcript-row[data-group-index]')){
      const box=row.getBoundingClientRect();if(box.bottom<=bounds.top||box.top>=bounds.bottom)continue;
      visibleRows++;
      rowRects.push({index:Number(row.dataset.groupIndex),top:box.top-bounds.top,bottom:box.bottom-bounds.top});
      for(const chunk of row.querySelectorAll('[data-markdown-chunk]')){
        const rect=chunk.getBoundingClientRect();
        if(rect.bottom>bounds.top&&rect.top<bounds.bottom&&!chunk.childElementCount)emptyChunks.push(Number(chunk.dataset.markdownChunk));
      }
      const walker=document.createTreeWalker(row,NodeFilter.SHOW_TEXT);
      let node;
      while((node=walker.nextNode())){
        if(!node.textContent.trim()||node.parentElement.closest('button,[aria-hidden="true"]')||getComputedStyle(node.parentElement).visibility==='hidden')continue;
        const range=document.createRange();range.selectNodeContents(node);
        if([...range.getClientRects()].some(rect=>rect.width>0&&rect.bottom>bounds.top&&rect.top<bounds.bottom)){
          visibleText++;example||=node.textContent.slice(0,80);
        }
      }
    }
    rowRects.sort((a,b)=>a.index-b.index);
    const start=rowRects[0]?.index===0?Math.max(0,24-position.top):0;
    const end=bounds.height-(rowRects.at(-1)?.index===session().groups.length-1?Math.max(0,16-(position.max-position.top)):0);
    let cursor=start,coveredPx=0,maxGapPx=0,maxOverlapPx=0,readingOrder=true;
    for(let i=0;i<rowRects.length;i++){
      const row=rowRects[i],top=Math.max(start,row.top),bottom=Math.min(end,row.bottom);
      maxGapPx=Math.max(maxGapPx,top-cursor);
      if(i){maxOverlapPx=Math.max(maxOverlapPx,Math.min(cursor,bottom)-top);if(row.top<rowRects[i-1].top)readingOrder=false;}
      coveredPx+=Math.max(0,bottom-Math.max(cursor,top));cursor=Math.max(cursor,bottom);
    }
    maxGapPx=Math.max(maxGapPx,end-cursor);
    return {...position,visibleText,visibleRows,example,rowRects,coveredPx,expectedPx:end-start,maxGapPx,maxOverlapPx,readingOrder,emptyChunks};
  },
  visual(){const groups=Array.from({length:3},(_,i)=>({...group(i,'请检查这段代码'),body:[{type:'assistant',id:i*3+2,ts:0,text:'answer-'+i+' **bold** 中文 😀 and [link](https://example.invalid)\\n\\n- Markdown list\\n- native content\\n\\n~~~js\\nconst round = '+i+';\\n~~~\\n\\nanswer-end-'+i}]}));replace(groups,'visual');},
  rich(){
    const g={user:{type:'user',id:101,ts:0,text:'请检查变更并给出结果。\\n保留原生选择、图片和工具详情。',images:[{name:'fixture.svg',mimeType:'image/svg+xml',data:btoa('<svg xmlns="http://www.w3.org/2000/svg" width="240" height="80"><rect width="240" height="80" fill="#41609a"/><text x="20" y="48" fill="white">image fixture</text></svg>')}]},body:[
      {type:'thought',id:102,ts:0,text:'Checking **native DOM** and scroll anchors.'},
      {type:'tool',id:103,ts:0,title:'Read fixture.ts',kind:'read',status:'completed',toolCallId:'visual-read',locations:[],content:[{type:'content',content:{type:'text',text:'export const ready = true;\\nsecond output line'}}]},
      {type:'tool',id:104,ts:0,title:'Check result',kind:'execute',status:'failed',toolCallId:'visual-failed',locations:[],content:[{type:'content',content:{type:'text',text:'exit 1: validation example'}}]},
      {type:'assistant',id:105,ts:0,text:'## 检查结果\\n\\nText with **bold**, *emphasis*, \`inline code\`, and [link](https://example.invalid).\\n\\n1. First numbered item\\n2. Second item\\n   - Nested bullet\\n\\n> A quoted result\\n\\n| Key | Value |\\n| --- | --- |\\n| DOM | native |\\n| Anchor | stable |\\n\\n~~~ts\\nconst ok = true;\\nconsole.log(ok);\\n~~~\\n\\nrich-end'}],turn:{type:'turn',id:106,ts:0,durationMs:1250,totalTokens:1234,stopReason:'end'}};
    replace([g],'rich');
    for(const key of ['turn-106','process-102','thought-102','tool-103','tool-104'])toggleExpanded(key,true);
  },
  foldImages(mode){
    const target=mode==='bottom'?7:4;
    const image={name:'fold.svg',mimeType:'image/svg+xml',data:btoa('<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60"><rect width="120" height="60" fill="#41609a"/></svg>')};
    const groups=Array.from({length:8},(_,i)=>({
      user:{type:'user',id:i*10+1,ts:0,text:'fold-images-'+i,images:[image]},
      body:[...(i===target?[{type:'tool',id:i*10+2,ts:0,title:'Fold image tool',kind:'read',status:'completed',toolCallId:'fold-images',locations:[],content:[{type:'content',content:{type:'text',text:'tool output line\\n'.repeat(40)}}]}]:[]),
        {type:'assistant',id:i*10+3,ts:0,text:'![fold image]('+location.origin+'/img-fold.svg)\\n\\nfold-image-end-'+i}],
      turn:{type:'turn',id:i*10+4,ts:0,durationMs:1000,stopReason:'end'},
    }));
    replace(groups,'fold-images');
    for(const key of ['turn-'+(target*10+4),'process-'+(target*10+2)])toggleExpanded(key,true);
    return target;
  },
  inline(){const g=group(0);g.body=[{type:'assistant',id:2,ts:0,text:'Search alpha **bold** omega tail'}];replace([g],'inline');},
  tall(){const groups=Array.from({length:60},(_,i)=>group(i));groups[30]={...groups[30],body:[{type:'assistant',id:92,ts:0,text:Array.from({length:700},(_,i)=>'tall-line-'+i+' stable reading anchor').join('\\n\\n')}]};replace(groups,'tall');},
  firstPaint(){paintedFrames=[];replace(Array.from({length:2000},(_,i)=>group(i)),'first-paint');captureFrames=8;},
  paintedFrames(){return paintedFrames;},
  deferred(kind){
    loadCalls=[];hydrationCount=0;hydrationLarge=kind==='above';const groups=Array.from({length:80},(_,i)=>group(i));
    groups[30]={user:{type:'user',id:9000,text:'deferred-round',ts:0},body:[
      {type:'thought',id:9001,ts:0,text:'',deferred:true},
      {type:'tool',id:9002,ts:0,title:'fixture tool',kind:'execute',status:'completed',toolCallId:'fixture-tool',content:[],locations:[],deferred:true},
      {type:'assistant',id:9003,ts:0,text:'deferred conclusion'}],turn:{type:'turn',id:9004,ts:0,durationMs:1000,stopReason:'end'}};
    for(const key of ['turn-9004','process-9001','process-9002','thought-9001','tool-9002'])toggleExpanded(key,false);
    replace(groups,'deferred-'+kind);
    if(kind==='above')for(const key of ['turn-9004','process-9001','thought-9001'])toggleExpanded(key,true);
  },
  releaseLoads(){for(const pending of [...pendingLoads.values()])pending.release();},
  rejectLoads(reason){for(const pending of [...pendingLoads.values()])pending.reject(reason);},
  noopLoads(){for(const pending of [...pendingLoads.values()])pending.noop();},
  coldTopDeferred(){
    loadCalls=[];hydrationCount=0;
    replace([],'cold-top-deferred',true);
    return {
      finish(){
        const groups=Array.from({length:80},(_,i)=>{
          const g=group(i,'topdef');
          if(i<20)g.body=[{...g.body[0],text:'',deferred:true}];
          return g;
        });
        setSession(s=>({...s,groups,loading:false}));
      },
    };
  },
  coldBottomDeferred(kind){
    loadCalls=[];hydrationCount=0;
    replace([],'cold-bottom-deferred-'+kind,true);
    const groups=Array.from({length:60},(_,i)=>group(i,'botdef'));
    groups[59]={
      user:{type:'user',id:88000,ts:0,text:'running-deferred-turn'},
      body:[
        {type:'thought',id:88001,ts:0,text:'',deferred:true},
        {type:'assistant',id:88002,ts:0,text:'live-output'},
      ],
    };
    setTimeout(()=>setSession(s=>({...s,groups,running:true,loading:false})),20);
  },
  loadingOverlayProbe(){
    const root=host().querySelector('.html-transcript');
    const space=root.querySelector('.html-transcript-space');
    const loading=root.querySelector('.html-transcript-loading');
    const rootRect=root.getBoundingClientRect();
    const loadingRect=loading?.getBoundingClientRect();
    return {
      hidden:getComputedStyle(space).visibility==='hidden',
      scrollTop:Math.round(root.scrollTop),
      spaceTop:Math.round(space.getBoundingClientRect().top-rootRect.top+root.scrollTop),
      loadingVisible:!!(loadingRect&&loadingRect.bottom>rootRect.top&&loadingRect.top<rootRect.bottom),
      loadingTop:loadingRect?Math.round(loadingRect.top-rootRect.top):null,
      retryText:root.querySelector('[data-history-loading]')?.textContent||'',
    };
  },
  coldStreamingLongMarkdown(){
    loadCalls=[];hydrationCount=0;
    replace([],'cold-stream-md',true);
    const longMd=('## Section\\n\\n'+('Detailed report 中文分析内容 and paragraph. '.repeat(12))+'\\n\\n').repeat(120)+'stream-md-anchor';
    const groups=Array.from({length:60},(_,i)=>group(i,'strmd'));
    groups[58]={...groups[58],body:[{...groups[58].body[0],text:longMd}]};
    groups[59]={
      user:{type:'user',id:99000,ts:0,text:'running-stream-turn'},
      body:[{type:'assistant',id:99001,ts:0,text:'streaming start\\n\\n'}],
    };
    setTimeout(()=>{
      setSession(s=>({...s,groups,running:true,loading:false}));
      let tick=0;
      stream=setInterval(()=>{
        tick++;
        setSession(s=>({...s,groups:s.groups.map((g,i)=>i===s.groups.length-1
          ?{...g,body:[...g.body,{type:'tool',id:100000+tick,ts:Date.now(),toolCallId:'sc-'+tick,title:'read file_'+tick,kind:'read',status:'completed',locations:[],content:[]},{type:'assistant',id:200000+tick,ts:Date.now(),text:'stream line '+tick}]}
          :g)}));
      },20);
    },20);
  },
  loadStats(){return {calls:loadCalls,pending:pendingLoads.size,hydrationCount};},
  loadFold(kind='paragraphs'){
    const groups=Array.from({length:12},(_,i)=>group(i));
    const payload=kind==='continuous'?'长'.repeat(724000):('large prompt 中文 😀 '+ 'paragraph '.repeat(12)+'\\n').repeat(6000).slice(0,724000);
    groups[4]={...groups[4],user:{...groups[4].user,text:'fold-start '+payload+' fold-search-target'}};
    toggleExpanded('user-text-13',false);replace(groups,'fold-'+kind);
  },
  loadSingle(kind){
    const g=group(0,'single');
    if(kind==='reply')g.body=[{type:'assistant',id:2,ts:0,text:'huge-reply-start\\n\\n'+('large answer **bold** 中文\\n\\n').repeat(12000)+'huge-reply-end'}];
    else g.user={...g.user,text:'huge-prompt-start '+(kind==='continuous'?'长'.repeat(724000):('large prompt 中文 😀\\n').repeat(50000).slice(0,724000))+' huge-prompt-end'};
    toggleExpanded('user-text-1',false);replace([g],'single-'+kind);
  },
  largeMarkdown(){
    const g=group(0,'large-markdown');
    g.body=[{type:'assistant',id:2,ts:0,text:Array.from({length:12000},(_,i)=>
      'markdown-paragraph-'+i+' **bold** '+(i>=5950&&i<=6150
        ? (i%8===0?'reading content '.repeat(10):'')
        : 'large answer 中文 '+('reading content ').repeat(2+i%7))+
      (i===24?' markdown-early-unique':i===6000?' markdown-middle-6000 alpha **bold** *emphasis* \`code\` omega':i===11976?' markdown-end-unique':'')
    ).join('\\n\\n')+'\\n\\nlarge-markdown-tail'}];
    replace([g],'large-markdown');
  },
  markdownSnapshot(capture=false){
    const root=document.querySelector('.html-transcript'),top=root.getBoundingClientRect().top;
    const chunks=[...root.querySelectorAll('[data-markdown-chunk]')];
    if(capture)window.markdownReading=chunks.flatMap(chunk=>[...chunk.children]).find(el=>{
      const rect=el.getBoundingClientRect();return rect.bottom>top&&rect.top<top+root.clientHeight;
    });
    const element=window.markdownReading,chunk=element?.closest('[data-markdown-chunk]');
    return {chunks:chunks.length,mounted:chunks.filter(el=>el.childElementCount).map(el=>Number(el.dataset.markdownChunk)),
      reading:element?{text:element.textContent,connected:element.isConnected,chunk:Number(chunk?.dataset.markdownChunk),
        offset:element.getBoundingClientRect().top-top,inset:element.getBoundingClientRect().top-(chunk?.getBoundingClientRect().top||0),
        chunkHeight:chunk?.getBoundingClientRect().height}:null};
  },
  switchRace(){handle.scrollToGroup(0);replace([group(0,'replacement')],'replacement');},
  fileLinks(){
    previews=[];const groups=Array.from({length:3},(_,i)=>group(i,'links'));
    groups[2].body=[{type:'assistant',id:8,ts:0,text:'links [\`a.ts\`](D:/proj/src/a.ts) [b](b.ts:12) [c](file:///D:/x/c.ts#L3) [web](https://example.invalid) see src/d.ts:5\\n\\nlinks-end'}];
    replace(groups,'links');
  },
  previews(){return previews;},
  // Samples each painted frame after a session switch (rAF, then a task after that frame's paint).
  async switchFrames(kind){
    const count={short:3,images:40}[kind]??2000,frames=[];
    const groups=Array.from({length:count},(_,i)=>group(i,kind));
    if(kind==='images')for(const [i,g] of groups.slice(-6).entries())g.body=[{...g.body[0],text:'image answer '+i+'\\n\\n![chart '+i+']('+location.origin+'/img-'+i+'.svg)\\n\\nimage-end-'+i}];
    if(kind==='dense')for(const g of groups)g.body=[{...g.body[0],text:'short answer'}];
    if(kind==='markdown'){const g=groups.at(-1);g.body=[{...g.body[0],text:('long **Markdown** paragraph 中文 '+ 'readable content '.repeat(20)+'\\n\\n').repeat(3000)+'markdown-tail'}];}
    // The last turn exceeds the 128-item history tail: its process items arrive deferred, like getThreadView;
    // the previous turn's answer is deferred too and is visible above it.
    if(kind==='deferred'){const g=groups.at(-1),prev=groups.at(-2);g.body=[{type:'thought',id:900001,ts:0,text:'',deferred:true},{type:'tool',id:900002,ts:0,title:'fixture tool',kind:'execute',status:'completed',toolCallId:'tail-tool',content:[],locations:[],deferred:true},...g.body];prev.body=[{...prev.body[0],text:'',deferred:true}];}
    replace(groups,'switch-'+kind);
    if(kind==='deferred')setTimeout(()=>this.releaseLoads(),50);
    for(let i=0;i<10;i++){
      await new Promise(resolve=>requestAnimationFrame(()=>setTimeout(resolve,0)));
      const root=host().querySelector('.html-transcript'),space=root.querySelector('.html-transcript-space');
      const c=this.scrollCoverage();
      frames.push({hidden:getComputedStyle(space).visibility==='hidden',status:root.querySelector('[role=status]')?.textContent||'',placeholder:!!root.querySelector('[data-history-loading]'),
        top:Math.round(c.top),max:Math.round(c.max),rows:(c.rowRects||[]).map(r=>r.index),gap:Math.round(c.maxGapPx??0),overlap:Math.round(c.maxOverlapPx??0),
        example:c.example||'',emptyChunks:c.emptyChunks||[],
        stale:[...root.querySelectorAll('.ht-user-text')].some(el=>!el.textContent.startsWith(kind+'-'))});
    }
    return frames;
  },
  // Cache-miss switch, exactly like openThread: currentId changes with an empty loading snapshot,
  // the items arrive in a later task. Samples every painted frame from before the data lands.
  async coldSwitchFrames(kind){
    const count={short:3,images:40}[kind]??2000,frames=[];
    const groups=Array.from({length:count},(_,i)=>group(i,kind));
    if(kind==='images')for(const [i,g] of groups.slice(-6).entries())g.body=[{...g.body[0],text:['image answer '+i,'','![chart '+i+']('+location.origin+'/img-'+i+'.svg)','','image-end-'+i].join(String.fromCharCode(10))}];
    if(kind==='markdown'){const g=groups.at(-1);g.body=[{...g.body[0],text:('long **Markdown** paragraph 中文 '+ 'readable content '.repeat(20)+String.fromCharCode(10,10)).repeat(3000)+'markdown-tail'}];}
    replace([],'cold-'+kind,true);
    const sample=()=>{
      const root=host().querySelector('.html-transcript'),space=root.querySelector('.html-transcript-space');
      const c=this.scrollCoverage();
      frames.push({hidden:getComputedStyle(space).visibility==='hidden',status:root.querySelector('[role=status]')?.textContent||'',placeholder:!!root.querySelector('[data-history-loading]'),
        top:Math.round(c.top),max:Math.round(c.max),rows:(c.rowRects||[]).map(r=>r.index),gap:Math.round(c.maxGapPx??0),overlap:Math.round(c.maxOverlapPx??0),
        example:c.example||'',emptyChunks:c.emptyChunks||[],
        stale:[...root.querySelectorAll('.ht-user-text')].some(el=>!el.textContent.startsWith(kind+'-'))});
    };
    await new Promise(resolve=>requestAnimationFrame(()=>setTimeout(resolve,0)));
    sample();
    setSession(s=>({...s,groups,loading:false}));
    for(let i=0;i<10;i++){ await new Promise(resolve=>requestAnimationFrame(()=>setTimeout(resolve,0))); sample(); }
    return frames;
  },
  cold(){replace([],'cold',true);},
  finishCold(){setSession(s=>({...s,groups:[group(0,'cold-ready')],loading:false}));},
  jump(index){cancelBottomFollow();handle.scrollToGroup(index);}, bottom(){enableBottomFollow();pinBottom();},
  scroll(delta){handle.scrollBy(delta);}, search(id,query){cancelBottomFollow();handle.revealMatch(id,query);},
  expanded(id){return !!state.expanded['user-text-'+id];},
  loadToolStream(text){
    const tools=Array.from({length:4},(_,i)=>({type:'tool',id:i+2,ts:0,kind:'read',title:'Lyra / read · file'+i+'.go',
      status:'completed',parallel:true,toolCallId:'call-'+i,locations:[],content:[],rawOutput:{durationMs:2}}));
    replace([{body:[...tools,{type:'thought',id:6,ts:0,text}]}],'tool-stream');
    toggleExpanded('process-2',true);
    setSession(s=>({...s,running:true}));
  },
  updateToolStream(id,patch){
    setSession(s=>({...s,groups:s.groups.map(g=>({...g,body:g.body.map(item=>item.id===id?{...item,...patch}:item)}))}));
  },
  loadThought(text){
    replace([{body:[{type:'thought',id:2,ts:0,text}]}],'thought-preview');
    setSession(s=>({...s,running:true}));
  },
  appendThought(delta){
    setSession(s=>({...s,groups:s.groups.map(g=>({...g,body:g.body.map(item=>({...item,text:item.text+delta}))}))}));
  },
  downScrollRace(above=false){
    const row=(i)=>'SCROLL-ROW-'+String(i).padStart(4,'0')+' '+('Stable native thought content as the task reads its data and waits for a background result. '.repeat(3));
    let n=240;
    const thought={type:'thought',id:2001,ts:0,text:Array.from({length:n},(_,i)=>row(i)).join('\\n\\n')};
    const tool={type:'tool',id:2002,ts:0,title:'Lyra / bash_poll',kind:'execute',status:'in_progress',toolCallId:'background-scroll',locations:[],content:[],rawOutput:{durationMs:0}};
    replace([{user:{type:'user',id:2000,ts:0,text:'Check the task while I read.'},body:above?[tool,thought]:[thought,tool]}],'scroll-race');
    for(const key of ['process-2001','process-2002','thought-2001','tool-2002'])toggleExpanded(key,true);
    setSession(s=>({...s,running:true}));
    stream=setInterval(()=>{
      streamTicks++;
      const delta='\\n\\n'+row(n++);
      setSession(s=>({...s,groups:s.groups.map(g=>({...g,body:g.body.map(t=>t.id===2001?{...t,text:t.text+delta}:above?t:{...t,status:streamTicks>5?'completed':'in_progress',rawOutput:{durationMs:streamTicks*13},content:[{type:'content',content:{type:'text',text:'Background work progress '+streamTicks}}]})}))}));
    },26);
  },
  pauseThought(){stop();},
  growUpperTool(){
    this.updateToolStream(2002,{status:'completed',rawOutput:{durationMs:1032},content:[{type:'content',content:{type:'text',text:Array.from({length:60},(_,i)=>'Background result line '+i+' actual retained data').join('\\n')}}]});
  },
  startStream(){
    stop();streamTicks=0;
    setSession(s=>({...s,running:true,groups:s.groups.map((g,i)=>i===s.groups.length-1?{...g,turn:undefined}:g)}));
    const id=session().id;
    stream=setInterval(()=>{
      if(session().id!==id){stop();return;}
      streamTicks++;
      setSession(s=>({...s,groups:s.groups.map((g,i)=>i===s.groups.length-1?{...g,body:[{...g.body[0],text:g.body[0].text+'\\n\\nstream-'+streamTicks+' '+ 'fresh content '.repeat(40)}]}:g)}));
    },60);
  },
  stopStream(){stop();setSession(s=>({...s,running:false}));},
  // Streams a fixed source string in bursts, like the real backend: fast and chunky.
  streamSource(source, burst=160, period=45, kind='answer'){
    stop();streamTicks=0;
    const mk=(text)=>({user:{type:'user',id:1,ts:0,text:'stream-source'},
      body:kind==='thought'
        ?[{type:'thought',id:2,ts:0,text},{type:'assistant',id:3,ts:0,text:'answer-stream-end'}]
        :[{type:'assistant',id:2,ts:0,text}],
      turn:undefined});
    replace([mk('')],'stream-'+kind);
    setSession(s=>({...s,running:true}));
    if(kind==='thought')for(const key of ['process-2','thought-2'])toggleExpanded(key,true);
    // Signal writes are batched to the end of the microtask, so capture the id on the first tick.
    let id;
    let shown='';
    stream=setInterval(()=>{
      id ??= session().id;
      if(session().id!==id){stop();return;}
      streamTicks++;
      shown=source.slice(0,Math.min(source.length,shown.length+burst));
      setSession(s=>({...s,groups:s.groups.map(g=>({...g,body:g.body.map(item=>item.type==='thought'||item.type==='assistant'?{...item,text:shown}:item)}))}));
      if(shown.length>=source.length)stop();
    },period);
  },
  // Per-frame: does a bottom-pinned transcript leave freshly streamed text below the fold?
  sampleFold(){
    const log=window.__fold=[];
    const sample=()=>{
      const host=document.querySelector('.html-transcript');
      if(host)log.push({scroll:Math.round(host.scrollTop),overshoot:Math.round(host.scrollHeight-host.scrollTop-host.clientHeight)});
      requestAnimationFrame(sample);
    };
    requestAnimationFrame(sample);
  },
  fold(){return window.__fold;},
  text, anchor, reset, sampleDom, selectedChatText,
  highlights(){return [...(CSS.highlights?.get('transcript-search')||[])].map(range=>({text:range.toString(),top:range.getBoundingClientRect().top}));},
  sameIds(label){const groups=session().groups.map(g=>({...g,user:g.user?{...g.user,text:label+' '+g.user.text}:undefined}));replace(groups,label);},
  stats(){const d=sampleDom();return {...d,peakRows,peakElements,reads:reads.size,readIndices:[...reads],
    top:handle?.scrollTop(),max:handle?.maxScrollTop(),active:handle?.activeGroup(),bottom:handle?.isAtBottom(),
    focused:handle?.hasFocusedInput(),streamTicks,parentPins,parentUserScrolls,stickToBottom,elapsed:performance.now()-phaseStart,gaps:[...gaps],longTasks:[...longTasks]};},
  async scrollFrames(count=180){
    cancelBottomFollow();handle.scrollToGroup(Math.floor(session().groups.length/2));
    for(let i=0;i<8;i++)await nextFrame();
    reset();
    for(let i=0;i<count;i++){
      handle.scrollBy(i<count/2?90:-90);
      await nextFrame();
      if(i%12===0)sampleDom();
    }
    return this.stats();
  }
};
render(()=>{
  createEffect(session,scheduleBottomPin);
  window.addEventListener('keydown',event=>{
    if(event.altKey||event.ctrlKey||event.metaKey||handle?.hasFocusedInput())return;
    const up=['ArrowUp','PageUp','Home'].includes(event.key)||(event.key===' '&&event.shiftKey);
    const down=['ArrowDown','PageDown','End'].includes(event.key)||(event.key===' '&&!event.shiftKey);
    if(!up&&!down)return;event.preventDefault();handle.scrollBy(down?100:-100);
    if(down&&handle.isAtBottom()&&!stickToBottom)enableBottomFollow();else if(!handle.isAtBottom())cancelBottomFollow();
  },true);
  if(!window.__scrollProbe)queueMicrotask(()=>new MutationObserver(sampleDom).observe(host(),{childList:true,subtree:true}));
  return <div id="fixture"><Transcript ref={value=>{handle=value;scheduleBottomPin();}} threadId={session().id}
    groups={session().groups} running={session().running} loading={session().loading} permissions={[]} loadItems={loadItems}
    onScroll={onScroll} onBrowseDetail={cancelBottomFollow}
    preview={false} readOnly={false} onReturnToCurrent={()=>{}} emptyHint="empty" /></div>;
},document.getElementById('root'));
`;
}

async function solid(source, filename) {
  const result = await transformAsync(source, { filename, babelrc: false, configFile: false,
    plugins: [[solidPlugin, { generate: 'dom', hydratable: false, dev: solidDev }]], parserOpts: { plugins: ['jsx', 'typescript'] } });
  return result.code;
}

async function bundle() {
  const outdir = path.join(output, '.bundle');
  return build({ absWorkingDir: sourceRoot, stdin: { contents: await solid(fixture(), path.join(sourceRoot, 'fixture.tsx')), resolveDir: sourceRoot, sourcefile: 'fixture.tsx', loader: 'ts' },
    bundle: true, write: false, outdir, entryNames: 'bundle', platform: 'browser', format: 'esm', target: 'es2022',
    conditions: solidDev ? ['browser', 'development'] : ['browser'], nodePaths: [deps], define: { 'import.meta.env.DEV': String(solidDev), 'import.meta.env.PROD': String(!solidDev) },
    loader: { '.woff2': 'file', '.woff': 'file', '.ttf': 'file', '.svg': 'file', '.png': 'file', '.webp': 'file' },
    plugins: [{ name: 'solid', setup(builder) {
      builder.onLoad({ filter: /\.[jt]sx$/ }, async ({ path: filename }) => ({ contents: await solid(await readFile(filename, 'utf8'), filename), loader: 'ts' }));
    } }],
  });
}

function summarize(stats) {
  const sorted = stats.gaps.slice().sort((a, b) => a - b);
  const percentile = p => sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * p) - 1)] ?? 0;
  return { elapsedMs: stats.elapsed, frames: sorted.length, frameP95Ms: percentile(.95), frameP99Ms: percentile(.99),
    frameMaxMs: Math.max(0, ...sorted), longTasks: stats.longTasks.length, longestTaskMs: Math.max(0, ...stats.longTasks),
    rows: stats.rows, elements: stats.elements, peakRows: stats.peakRows, peakElements: stats.peakElements, readGroups: stats.reads };
}
function checkBounded(stats, label) {
  assert.ok(stats.peakRows <= limits.rows, `${label}: ${stats.peakRows} mounted rows > ${limits.rows}`);
  assert.ok(stats.peakElements <= limits.elements, `${label}: ${stats.peakElements} DOM elements > ${limits.elements}`);
}
function checkFrames(stats, label) {
  const m = summarize(stats);
  assert.ok(m.frames >= 30, `${label}: insufficient frames (${m.frames})`);
  assert.ok(m.frameP95Ms <= limits.frameP95Ms, `${label}: p95 ${m.frameP95Ms.toFixed(1)}ms > ${limits.frameP95Ms}ms`);
  assert.ok(m.frameMaxMs <= limits.frameMaxMs, `${label}: worst frame ${m.frameMaxMs.toFixed(1)}ms > ${limits.frameMaxMs}ms`);
}

async function run(browser, port, report, browserPath) {
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 1, reducedMotion: 'reduce' });
  // Fixtures contain no remote images: prevent accidental IPC/provider/network side effects.
  await context.route('**/*', route => new URL(route.request().url()).origin === `http://127.0.0.1:${port}` ? route.continue() : route.abort());
  if (selectedChecks.some(prefix => prefix.startsWith('scroll-hotpath'))) await context.addInitScript(installScrollProbe);
  const page = await context.newPage();
  report.parentContract = 'ChatView onScroll/direction, microtask bottom pin, browse-detail cancellation, input keyboard guard; no full App/Tauri backend';
  const errors = [];
  report.checks = [];
  page.setDefaultTimeout(10000);
  page.on('pageerror', error => errors.push(error.message));
  page.on('console', message => {
    if (/\[(?:FLUSH_IN_EFFECT_CALLBACK|PRIMITIVE_IN_EFFECT_CALLBACK|REACTIVE_WRITE_IN_OWNED_SCOPE)\]/.test(message.text())) errors.push(message.text());
  });
  const waitText = text => page.waitForFunction(text => window.test?.text().includes(text), text, { timeout: 15000 });
  const stats = () => page.evaluate(() => window.test.stats());
  const settle = () => page.evaluate(async () => { for (let i = 0; i < 8; i++) await new Promise(requestAnimationFrame); });
  const waitBottom = () => page.waitForFunction(() => { const s=window.test.stats();return s.max-s.top<=2; });
  const screenshot = name => page.locator('#fixture').screenshot({ path: path.join(output, `${name}.png`) });
  let checkDepth = 0;
  async function check(name, fn) {
    if (!checkDepth && selectedChecks.length && !selectedChecks.some(prefix => name.startsWith(prefix))) {
      report.checks.push({ name, skipped: true }); return;
    }
    checkDepth++;
    try { await fn(); report.checks.push({ name, passed: true }); }
    catch (error) {
      const s = await stats().catch(() => null);
      report.checks.push({ name, passed: false, error: error.message, stats: s ? { ...summarize(s), active: s.active, top: s.top, max: s.max } : null });
      await screenshot(`failure-${name}`).catch(() => {});
    } finally { checkDepth--; }
  }
  async function openEditor(index) {
    await page.locator(`[data-group-index="${index}"]`).getByRole('button', { name: '编辑消息', exact: true }).click();
  }
  async function clickLabel(label) {
    await page.locator('#fixture').getByRole('button', { name: new RegExp(label) }).first().click();
  }
  try {
    await page.goto(`http://127.0.0.1:${port}/`, { waitUntil: 'load' });
    await page.waitForFunction(() => window.test?.stats().top !== undefined);
    assert.equal(await page.locator('#fixture canvas').count(), 0, 'HTML transcript must not paint text into a canvas');
    assert.equal(await page.locator('.html-transcript').getAttribute('tabindex'), '0', 'Transcript must be keyboard focusable');
    if (selectedChecks.some(prefix => prefix.startsWith('scroll-hotpath'))) {
      await check('scroll-hotpath', () => scrollHotpath({ page, context, output, report, check, settle }));
    }
    await check('rg-empty-query', async () => {
      // Run real read-only queries against a disposable local fixture, then
      // replay the native command_execution receipt shape in the actual UI.
      const dir = await mkdtemp(path.join(tmpdir(), 'nova-rg-empty-'));
      try {
        await mkdir(path.join(dir, 'docs/reference'), {recursive:true});
        await writeFile(path.join(dir, 'docs/reference/present.md'), 'present\n');
        const windows = process.platform === 'win32';
        const shell = windows ? 'powershell.exe' : 'bash';
        // Do not let a caller's ripgrep config or a PowerShell profile/alias
        // change these isolated fixture commands or their output.
        const fixtureEnv = {...process.env};
        delete fixtureEnv.RIPGREP_CONFIG_PATH;
        const spawn = (program,argv) => spawnSync(program,argv,{cwd:dir,env:fixtureEnv,encoding:'utf8',timeout:15000,windowsHide:true});
        const verifyProc = (proc,label) => {
          console.log('rg fixture probe', {label,code:proc.status,stdout:proc.stdout,stderr:proc.stderr,error:proc.error?.message});
          assert.ifError(proc.error);
          assert.equal(proc.signal,null);
          assert.equal(typeof proc.status,'number',label);
          return proc;
        };
        const version=verifyProc(spawn('rg',['--version']),'PATH executable');
        assert.equal(version.status,0,'A real ripgrep executable is required on PATH');
        assert.match(version.stdout,/^ripgrep \d+\.\d+\.\d+/,'must be upstream ripgrep');
        const directMatch=verifyProc(spawn('rg',['-n','present','docs/reference']),'known matching file');
        assert.equal(directMatch.status,0,'real fixture file must contain the matching text');
        const assertKnownMatch = text => assert.match(text.replaceAll('\\','/'),/docs\/reference\/present\.md:1:present\r?\n?$/,'expected the actual file and matching line');
        assertKnownMatch(directMatch.stdout);
        const run = command => {
          const started = Date.now();
          const argv=windows?['-NoProfile','-NonInteractive','-Command',command]:['-c',command];
          const proc=verifyProc(spawn(shell,argv),shell+': '+command);
          let text=proc.stdout||'';
          if(proc.stderr){if(text&&!text.endsWith('\n'))text+='\n';text+=proc.stderr;}
          if(proc.status!==0){if(text&&!text.endsWith('\n'))text+='\n';text+='Command exited with code '+proc.status;}
          return {command,text:text||'(no output)',code:proc.status,started,ended:Date.now(),stdout:proc.stdout||'',stderr:proc.stderr||''};
        };
        const shellVersion=run('rg --version');
        assert.equal(shellVersion.code,0,'the actual shell must resolve ripgrep too');
        assert.equal(shellVersion.stdout.split(/\r?\n/)[0],version.stdout.split(/\r?\n/)[0],'shell must resolve the same ripgrep version');
        const cases=[
          [run("rg --files -uu docs/reference -g '20261211.md' -g '业务Wiki.md' -g 'bizwiki-handoff.html' -g 'process notes.md'"),'未找到匹配文件'],
          [run("rg -n 'absent' docs/reference"),'未找到匹配内容'],
          [run("rg -n 'present' docs/reference"),undefined],
          [run("rg --files docs/missing"),undefined],
          [run("rg -n 'absent' docs/reference; exit 1"),undefined],
          [run('exit 1'),undefined],
          [run("rg -q 'absent' docs/reference"),undefined],
          // A real matching file can still produce exit1/empty when the
          // caller deliberately supplies a zero maximum match count.
          [run("rg --max-count 0 'present' docs/reference"),undefined],
          [run("rg --max-count=0 'present' docs/reference"),undefined],
          [run("rg -m 00 'present' docs/reference"),undefined],
          [run("rg -m0 'present' docs/reference"),undefined],
          [run("rg -m1 'absent' docs/reference"),'未找到匹配内容'],
          [run("rg --max-count=1 'absent' docs/reference"),'未找到匹配内容'],
        ];
        assert.deepEqual(cases.slice(0,3).map(([r])=>r.code),[1,1,0]);
        assertKnownMatch(cases[2][0].stdout);
        assert(cases[3][0].stderr.length>0&&cases[3][0].code!==0,'missing path remains a genuine diagnostic');
        const directMissing=verifyProc(spawn('rg',['--files','docs/missing']),'actual missing path');
        assert.equal(directMissing.status,2,'ripgrep itself must report the actual path error');
        assert(directMissing.stderr.length>0);
        assert(cases.slice(4).every(([r])=>r.code===1));
        for(const [result,label] of cases)if(label){
          assert.equal(result.stdout,'','actual no-match stdout: '+result.command);
          assert.equal(result.stderr,'','actual no-match stderr: '+result.command);
        }
        for(const [result] of cases.slice(7,11)){
          assert.equal(result.stdout,'','actual zero-limit stdout: '+result.command);
          assert.equal(result.stderr,'','actual zero-limit stderr: '+result.command);
        }
        const item = (result,id) => ({type:'tool',id,ts:0,toolCallId:'rg-'+id,kind:'execute',title:result.command,
          status:result.code===0?'completed':'failed',locations:[],rawInput:{command:result.command},
          rawOutput:{exitCode:result.code,executionStartedAt:result.started,executionEndedAt:result.ended,
            durationMs:result.ended-result.started,...(result.code===0?{}:{isError:true})},
          content:[{type:'content',content:{type:'text',text:result.text}}]});
        for(const [width, theme] of [[1280,'ink-dark'],[390,'ink-dark'],[1280,'ink-light'],[390,'ink-light']]){
          await page.setViewportSize({width,height:800});
          await page.evaluate(t=>document.documentElement.dataset.theme=t,theme);
          for(const [index,[result,label]] of cases.entries()){
            const rowItem=item(result,1300+index);
            await page.evaluate(x=>window.test.printedTool([x],true),rowItem);await settle();
            const row=page.locator('[data-item-id="'+rowItem.id+'"]');
            if(!(await row.count())){
              const fold=page.locator('.ht-process-fold').first();
              if(label){assert((await fold.innerText()).includes(label));assert(!(await fold.innerText()).includes('失败'));}
              if(await fold.count())await fold.click();
            }
            await row.waitFor();
            assert.equal(await row.getAttribute('data-status'),rowItem.status,'keep original status');
            assert.equal(await row.locator('.ht-failed').count(),result.code!==0&&!label?1:0,result.command);
            assert.equal(await row.locator('.ht-search-empty').count(),label?1:0,result.command);
            if(label)assert.equal(await row.locator('.ht-search-empty').innerText(),label);
            const isRed=await row.evaluate(el=>{
              const probe=document.createElement('span');probe.style.color='var(--red)';el.appendChild(probe);
              const red=getComputedStyle(probe).color;probe.remove();
              return getComputedStyle(el.querySelector('.ht-tool-line')).color===red;
            });
            assert.equal(isRed,result.code!==0&&!label,theme+' '+result.command);
            const line=row.locator('.ht-tool-line');
            if(await line.getAttribute('aria-expanded')==='false')await line.click();
            await row.locator('.ht-tool-output').waitFor();
            assert.equal(await row.locator('.ht-tool-output').textContent(),result.text.trim(),'raw receipt stays readable');
            assert(await row.evaluate(el=>el.scrollWidth<=el.clientWidth+1),'tool row must not overflow');
            if(index===0)await screenshot('rg-empty-'+theme+'-'+width);
            // Refresh persisted receipt and prove the classification is stable.
            if(label){
              await page.evaluate(x=>window.test.printedTool([JSON.parse(JSON.stringify(x))],true),rowItem);
              await settle();
              if(!(await row.count())){
                const fold=page.locator('.ht-process-fold').first();
                assert((await fold.innerText()).includes(label));assert(!(await fold.innerText()).includes('失败'));
                await fold.click();
              }
              assert.equal(await row.locator('.ht-search-empty').innerText(),label);
              await page.evaluate(x=>window.test.printedTool([x],false),rowItem);
              await settle();
              const turn=page.locator('.ht-turn-fold').first();
              if(await turn.count() && await turn.getAttribute('aria-expanded')==='false')await turn.click();
              const fold=page.locator('.ht-process-fold').first();
              assert((await fold.innerText()).includes(label));assert(!(await fold.innerText()).includes('失败'));
            }
          }
        }
        console.log('rg receipt matrix',cases.map(([r,label])=>({command:r.command,code:r.code,empty:!!label,stderr:!!r.stderr})));
        await page.evaluate(()=>document.documentElement.dataset.theme='ink-dark');
        await page.setViewportSize({width:1280,height:800});
      }finally{await rm(dir,{recursive:true,force:true});}
    });
    await check('advisor-confirmed-reply', async () => {
      const assistant = (id,text) => ({type:'assistant',id,ts:12,text});
      const user = {type:'user',id:1,ts:10,text:'只读规划；这一句本身不能证明角色。'};
      const plan = {plan:'先看现有规则。\n再改一处。',acceptance:['测试返回预期结果。','原行为不变。']};
      const send = async (raw,role='planner',extra={}) => {
        const hashed=createHash('sha256').update(raw.trim()).digest('hex');
        const group={user,body:[assistant(2,raw)],turn:{type:'turn',id:3,ts:14,durationMs:12,stopReason:'end_turn',turnInstanceId:"completed-occurrence",
          advisorReply:{role,itemIds:[2],sourceSha256:hashed,turnInstanceId:"completed-occurrence"}},...extra};
        await page.evaluate(g=>window.test.advisorGroup(g),group);await settle();return group;
      };
      for (const width of [1120,390]) {
        await page.setViewportSize({width,height:800});
        const raw=JSON.stringify(plan);const g=await send(raw);
        const card=page.locator('.ht-advisor-reply');
        assert.equal(await card.count(),1,'a settled native planner reply must present its approved schema');
        assert.ok((await card.innerText()).includes('验收标准'));
        assert.equal((await card.innerText()).includes('{"plan"'),false);
        await card.locator('summary').click();assert.equal(await card.locator('pre').textContent(),raw);
        await card.locator('summary').click();
        await send(JSON.stringify({verdict:'unknown',evidence:['缺少可复查文件'],issues:['需要核对输入']}),'verifier');
        assert.match(await card.innerText(),/无法核实/);
        for(const extra of [{turn:undefined},{turn:{...g.turn,advisorReply:undefined}},{turn:{...g.turn,stopReason:'cancelled'}},
          {turn:{...g.turn,advisorReply:{...g.turn.advisorReply,sourceSha256:'0'.repeat(64)}}},
          {turn:{...g.turn,turnInstanceId:'rewritten-occurrence'}},
          {body:[assistant(2,'{"plan":"手工改过的记录","acceptance":["不能冒充原结果"]}')] }]){
          await send(raw,'planner',extra);assert.equal(await card.count(),0,'not a matching host-confirmed receipt');
        }
        await send('{"plan":','planner');assert.equal(await card.count(),0);
        await send('{"plan":"xx","acceptance":[]}','planner');assert.equal(await card.count(),0);
        await send('{"verdict":"pass","evidence":["读了"],"issues":["有问题"]}','verifier');assert.equal(await card.count(),0);
        const p1='{"plan":"分段回复",',p2='"acceptance":["通过"]}',both=p1+'\n\n'+p2;
        const multi={...g,body:[assistant(2,p1),assistant(4,p2)],turn:{...g.turn,id:5,
          advisorReply:{role:'planner',itemIds:[2,4],sourceSha256:createHash('sha256').update(both).digest('hex'),turnInstanceId:g.turn.turnInstanceId}}};
        await send(raw,'planner',multi);assert.equal(await card.count(),1);assert.ok((await card.innerText()).includes('分段回复'));
      }
    });
    if (process.env.NOVA_ADVISOR_NATIVE_FIXTURE) await check('advisor-confirmed-reply-native-transcript', async () => {
      const group=JSON.parse(await readFile(process.env.NOVA_ADVISOR_NATIVE_FIXTURE,'utf8'));
      const original=group.body.find(i=>i.id===group.turn.advisorReply.itemIds[0]).text;
      const plan=JSON.parse(original).plan;
      for (const width of [1120,390]) {
        await page.setViewportSize({width,height:800});
        await page.evaluate(g=>window.test.advisorGroup(g),group);await settle();
        const card=page.locator('.ht-advisor-reply');
        assert.equal(await card.count(),1);assert.equal(await card.locator('p').innerText(),plan);
        assert.equal(await card.locator('li').count(),2);
        await screenshot('advisor-reply-'+width);
        const details=card.locator('details');
        if (await details.getAttribute('open')===null) await card.locator('summary').click();
        assert.equal(await card.locator('pre').textContent(),original);
        await card.locator('summary').click();
      }
    });
    await check('printed-tool-presentation', async () => {
      const prefix = '实际 A 已核实为 11。😀\n接下来还需要通过终端读取 B：\n';
      const raw = '[Called tool bash with {"command":"cat b.txt && printf SAFE_FIXTURE_ONLY","timeout":12}]\n';
      const text = prefix + raw;
      const mark = {
        version: 1, suffixStartUtf16: prefix.length, sourceUtf16Len: text.length,
        sourceSha256: createHash('sha256').update(text).digest('hex'), recoveryRequested: true,
      };
      const base = {type:'assistant',id:911,ts:0,text};
      const marked = {...base,printedTool:mark};
      const original = JSON.stringify(marked);
      for (const width of [390,1280]) {
        await page.setViewportSize({width,height:800});
        // The bridge already emitted the original cumulative text before its
        // stop→Recovery annotation. It must not flash the printed arguments.
        const partial = {...base,text:text.slice(0,-3)};
        await page.evaluate(item => window.test.printedTool([item],true), partial);
        await waitText('实际 A 已核实为 11');
        await settle();
        // Wait through the renderer's real stream reveal/prebuffer.
        await page.waitForTimeout(750);
        assert.equal((await page.locator('[data-item-id="911"]').innerText()).includes('SAFE_FIXTURE_ONLY'),false,'unconfirmed active tail must not flash raw protocol');
        assert.equal(await page.locator('.ht-printed-tool').count(),0,'unconfirmed stream is not verified');
        await page.evaluate(item => window.test.printedUpsert(item), base);
        await settle();
        await page.waitForTimeout(750);
        assert.equal((await page.locator('[data-item-id="911"]').innerText()).includes('SAFE_FIXTURE_ONLY'),false,'completed raw snapshot must wait for the authoritative marker');
        assert.equal(await page.locator('.ht-printed-tool').count(),0,'pending text is not a tool');
        await page.evaluate(item => window.test.printedUpsert(item), marked);
        await waitText('实际 A 已核实为 11');
        await settle();
        const row=page.locator('[data-item-id="911"]');
        const card=row.locator('.ht-printed-tool');
        assert.equal(await card.count(),1,'only a host-authenticated completed record folds');
        assert.equal(await row.count(),1,'same assistant row, no extra message');
        assert.equal((await row.innerText()).includes('SAFE_FIXTURE_ONLY'),false,'raw protocol stays folded by default');
        assert.match(await card.innerText(), /未执行/);
        const toggle=card.getByRole('button');
        assert.equal(await toggle.getAttribute('aria-expanded'),'false');
        await screenshot('printed-tool-'+width+'-folded');
        await toggle.click();
        assert.equal(await toggle.getAttribute('aria-expanded'),'true');
        assert.equal(await card.locator('pre').textContent(),raw,'expand retains exact original suffix including whitespace');
        await screenshot('printed-tool-'+width+'-expanded');
        assert.ok(await row.evaluate(el=>el.scrollWidth<=el.clientWidth+1),'mobile/desktop record must not overflow');
        await toggle.click();
        assert.equal((await row.innerText()).includes('SAFE_FIXTURE_ONLY'),false);

        // Persisted metadata roundtrips as part of the same assistant row.
        await page.evaluate(item => window.test.printedTool([JSON.parse(item)]),original);
        await waitText('实际 A 已核实为 11');
        await settle();
        assert.equal(await page.locator('.ht-printed-tool').count(),1,'reload retains typed metadata');
        assert.equal((await page.locator('[data-item-id="911"]').innerText()).includes('SAFE_FIXTURE_ONLY'),false);
        await page.evaluate(() => window.test.search(911,'SAFE_FIXTURE_ONLY'));
        await waitText('SAFE_FIXTURE_ONLY');
        assert.equal(await page.locator('[data-item-id="911"] .ht-printed-tool-toggle').getAttribute('aria-expanded'),'true');

        // A genuine tool card remains an independent actual tool display.
        const tool = {type:'tool',id:912,ts:0,kind:'execute',title:'Lyra / bash',toolCallId:'real-fixture-tool',
          status:'completed',locations:[],content:[{type:'content',content:{type:'text',text:'ACTUAL_TOOL_RESULT_FIXTURE'}}]};
        await page.evaluate(({item,tool})=>{window.test.printedTool([item,tool],true);}, {item:marked,tool});
        await waitText('实际 A 已核实为 11');
        const actual = page.locator('[data-item-id="912"]');
        await page.locator('.ht-process-fold').click();
        await actual.waitFor();
        assert.equal(await actual.getAttribute('data-status'),'completed');
        await actual.locator('.ht-tool-line').click();
        await waitText('ACTUAL_TOOL_RESULT_FIXTURE');
        assert.equal(await page.locator('.ht-printed-tool').count(),1);

        // Deferred history does not fold an empty or incomplete view. The
        // real full item arriving for the same ID restores its annotation.
        await page.evaluate(item=>window.test.printedTool([item]), {...marked,text:'',deferred:true});
        await page.locator('[data-history-loading]').waitFor();
        assert.equal(await page.locator('.ht-printed-tool').count(),0);
        await page.evaluate(item=>{window.test.printedUpsert(item);window.test.noopLoads();}, marked);
        await waitText('实际 A 已核实为 11');
        assert.equal(await page.locator('.ht-printed-tool').count(),1);

        // No raw suppression or fabricated tool card on absent/stale/unknown
        // metadata. Real examples, quotes and later text remain untouched.
        for (const invalid of [
          base,
          {...marked,printedTool:{...mark,sourceSha256:'0'.repeat(64)}},
          {...marked,text:text+'后续真实文字'},
          {...marked,printedTool:{...mark,version:99}},
          {...base,text:'~~~text\n'+raw+'~~~'},
          {...base,text:'> '+raw},
        ]) {
          await page.evaluate(item=>window.test.printedTool([item]),invalid);
          await waitText('SAFE_FIXTURE_ONLY');
          assert.equal(await page.locator('.ht-printed-tool').count(),0);
          assert.equal(await page.locator('[data-item-id="911"]').count(),1);
        }
      }
      await page.setViewportSize({width:1280,height:800});
    });
    await check('printed-tool-presentation-protocol-envelope-v2', async () => {
      const group=[
        '[Called tool read with {"path":"a.txt"}]',
        '[Called tool mcp with {"op":"call","server":"fixture","tool":"lookup","arguments":{}}]',
        '[Called tool bash with {"command":"echo ENVELOPE_RAW_FIXTURE"}]',
      ].join('\n');
      const thought='<thinking>nested <thinking>ENVELOPE_RAW_FIXTURE</thinking> done</thinking>';
      const make=(text,end,count,thinking,recoveryRequested=false)=>({type:'assistant',id:911,ts:0,text,
        printedTool:{version:2,suffixStartUtf16:0,sourceUtf16Len:text.length,endUtf16:end,recordCount:count,thinking,
          sourceSha256:createHash('sha256').update(text).digest('hex'),recoveryRequested}});
      for(const width of [390,1280]){
        await page.setViewportSize({width,height:800});
        const marked=make(group,group.length,3,false);
        // New provider boundary sends only an atomic verified snapshot, not
        // a stream of unmarked tool prose. Exercise that exact UI contract.
        await page.evaluate(item=>window.test.printedTool([item],true),marked);
        const row=page.locator('[data-item-id="911"]');
        await row.locator('.ht-printed-tool-toggle').waitFor();
        await settle();await page.waitForTimeout(300);
        assert.equal((await row.innerText()).includes('ENVELOPE_RAW_FIXTURE'),false);
        await page.evaluate(item=>window.test.printedUpsert(item),make(group,group.length,3,false,true));
        assert.equal(await row.locator('.ht-printed-tool-toggle').count(),1);
        await row.locator('.ht-printed-tool-toggle').click();
        assert.equal(await row.locator('.ht-printed-tool-raw').textContent(),group);
        assert.ok(await row.evaluate(el=>el.scrollWidth<=el.clientWidth+1));
        await row.locator('.ht-printed-tool-toggle').click();
        const answer=thought+'\nNATURAL_ANSWER_FIXTURE';
        const thoughtItem=make(answer,thought.length,0,true);
        await page.evaluate(()=>window.test.printedTool([{type:'assistant',id:911,ts:0,text:'\nNATURAL_ANSWER_FIXTURE'}],true));
        await waitText('NATURAL_ANSWER_FIXTURE');
        assert.equal(await row.locator('.ht-printed-tool').count(),0,'ordinary suffix streams before final attestation');
        await page.evaluate(item=>window.test.printedUpsert(item),thoughtItem);
        await row.locator('.ht-printed-tool-toggle').waitFor();
        await waitText('NATURAL_ANSWER_FIXTURE');
        assert.equal((await row.innerText()).includes('ENVELOPE_RAW_FIXTURE'),false);
        await row.locator('.ht-printed-tool-toggle').click();
        assert.equal(await row.locator('.ht-printed-tool-raw').textContent(),thought);
        assert.ok((await row.innerText()).includes('NATURAL_ANSWER_FIXTURE'));
        await row.locator('.ht-printed-tool-toggle').click();
        // Persisted presentation remains exact; stale and fabricated markers
        // must never hide ordinary user-visible source or create a tool card.
        for(const invalid of [
          {...marked,printedTool:undefined},
          {...marked,printedTool:{...marked.printedTool,endUtf16:4}},
          {...marked,printedTool:{...marked.printedTool,sourceSha256:'0'.repeat(64)}},
          {...marked,text:group+' ordinary appended text'},
        ]){
          await page.evaluate(item=>window.test.printedTool([item]),invalid);
          await waitText('ENVELOPE_RAW_FIXTURE');
          assert.equal(await row.locator('.ht-printed-tool').count(),0);
        }
      }
      await page.setViewportSize({width:1280,height:800});
    });
    await check('printed-tool-stream-lifecycle', async () => {
      const prefix='已记录 A。😀\n接下来还需要读取 B：\n';
      const raw='[Called tool bash with {"command":"cat STREAM_RAW_FIXTURE","timeout":12}]\n';
      const make = text => ({type:'assistant',id:911,ts:0,text});
      const row = page.locator('[data-item-id="911"]');
      const assertHidden = async () => {
        await settle();
        await page.waitForTimeout(250);
        assert.equal((await row.innerText()).includes('STREAM_RAW_FIXTURE'),false);
        assert.equal((await row.innerText()).includes('[Called tool'),false);
        assert.equal(await row.locator('.ht-printed-tool').count(),0);
      };
      // Chunk boundary can occur inside the sentinel, tool name or command.
      // Reasoning and usage can arrive during the same response.
      await page.evaluate(item=>window.test.printedTool([item],true),make(prefix));
      await waitText('已记录 A');
      for(const end of [1,7,12,17,24,raw.indexOf('FIXTURE')+3,raw.length]) {
        await page.evaluate(item=>window.test.printedUpsert(item),make(prefix+raw.slice(0,end)));
        await assertHidden();
      }
      await page.evaluate(()=>window.test.printedAppend({type:'thought',id:912,ts:0,text:'同一响应中的晚到思考'}));
      await assertHidden();
      const full=prefix+raw;
      // A fresh live snapshot (e.g. reopen while generation is in flight)
      // still protects only the transient tail, even with no host marker yet.
      await page.evaluate(item=>window.test.printedTool([item],true),make(full));
      await assertHidden();
      const marker={version:1,suffixStartUtf16:prefix.length,sourceUtf16Len:full.length,
        sourceSha256:createHash('sha256').update(full).digest('hex'),recoveryRequested:true};
      await page.evaluate(item=>window.test.printedUpsert(item),{...make(full),printedTool:marker});
      await row.locator('.ht-printed-tool-toggle').waitFor();
      await row.locator('.ht-printed-tool-toggle').click();
      assert.equal(await row.locator('.ht-printed-tool-raw').textContent(),raw);
      await row.locator('.ht-printed-tool-toggle').click();
      assert.equal((await row.innerText()).includes('STREAM_RAW_FIXTURE'),false);
      // Legitimate examples/quotes, invalid tool names, and normal text that
      // continues after a suspect line must be readable during the stream.
      for(const ordinary of [
        '展示代码示例：\n~~~text\n'+raw+'~~~',
        '引用原文：\n> '+raw,
        '这里是普通文字，内联 '+raw,
        prefix+raw+'这是后来继续生成的普通句子。',
        prefix+'[Called tool unknown with {"path":"STREAM_RAW_FIXTURE"}]',
        prefix+'[Called to another person] STREAM_RAW_FIXTURE',
        prefix+'[Called tool bash is merely a label] STREAM_RAW_FIXTURE',
      ]) {
        await page.evaluate(item=>window.test.printedTool([item],true),make(ordinary));
        await row.getByText(/STREAM_RAW_FIXTURE/).first().waitFor();
        assert.equal(await row.locator('.ht-printed-tool').count(),0);
      }
      // A matching-looking unverified line is not discarded. A genuine
      // answer boundary, genuine tool, or interrupted final turn releases it.
      for(const end of ['boundary','actual tool','cancelled','error','end_turn']) {
        await page.evaluate(item=>window.test.printedTool([item],true),make(full));
        await assertHidden();
        if (end==='boundary') {
          await page.evaluate(()=>window.test.printedAppend({type:'system',id:912,ts:0,level:'answer-boundary',text:''}));
        } else if(end==='actual tool') {
          await page.evaluate(()=>window.test.printedAppend({type:'tool',id:912,ts:0,kind:'read',title:'实际读文件',
            toolCallId:'real-fixture-tool',status:'completed',locations:[],content:[]}));
        } else {
          await page.evaluate(reason=>window.test.printedFinish(reason),end);
        }
        await row.getByText(/STREAM_RAW_FIXTURE/).first().waitFor();
        assert.equal(await row.locator('.ht-printed-tool').count(),0);
      }
      const malformed=prefix+'[Called tool bash with {"command":"STREAM_RAW_FIXTURE"';
      await page.evaluate(item=>window.test.printedTool([item],true),make(malformed));
      await assertHidden();
      await page.evaluate(()=>window.test.printedFinish('error'));
      await row.getByText(/STREAM_RAW_FIXTURE/).first().waitFor();
      assert.equal(await row.locator('.ht-printed-tool').count(),0);
    });
    await check('printed-tool-stream-lifecycle-bounded-cap', async () => {
      const prefix='已记录 A。😀\n接下来还需要核实 B：\n';
      const sentinel='[Called tool ';
      const make=text=>({type:'assistant',id:911,ts:0,text});
      const row=page.locator('[data-item-id="911"]');
      // Actual marker guard measures the complete record's UTF-8 bytes,
      // including the sentinel and closing bracket (not UTF-16).
      const makePayload=(bytes,char,complete)=>{
        const before='bash with {"command":"CAP_BOUNDARY_FIXTURE';
        const after=complete?'"}':'';
        const available=bytes-Buffer.byteLength(sentinel+before+after+(complete?']':''));
        const units=Math.floor(available/Buffer.byteLength(char));
        return before+char.repeat(units)+'x'.repeat(available-units*Buffer.byteLength(char))+after;
      };
      const hidden=async()=>{
        await row.getByText(/已记录 A/).waitFor();
        await settle();await page.waitForTimeout(250);
        assert.equal((await row.innerText()).includes('CAP_BOUNDARY_FIXTURE'),false,"valid/bounded prefix must stay held");
        assert.equal(await row.locator('.ht-printed-tool').count(),0);
      };
      for(const char of ['x','界','😀']) {
        const payload=makePayload(8192,char,true);
        assert.equal(Buffer.byteLength(sentinel+payload+']'),8192);
        const raw=sentinel+payload+']\n';
        const text=prefix+raw;
        await page.evaluate(item=>window.test.printedTool([item],true),make(text));
        await hidden();
        const marker={version:1,suffixStartUtf16:prefix.length,sourceUtf16Len:text.length,
          sourceSha256:createHash('sha256').update(text).digest('hex'),recoveryRequested:true};
        await page.evaluate(item=>window.test.printedUpsert(item),{...make(text),printedTool:marker});
        await row.locator('.ht-printed-tool-toggle').click();
        assert.equal(await row.locator('pre').textContent(),raw);
        const partial=makePayload(8189,char,false);
        assert.equal(Buffer.byteLength(sentinel+partial),8189);
        await page.evaluate(item=>window.test.printedTool([item],true),make(prefix+sentinel+partial));
        await hidden();
        // Actual appended character crosses the hard payload boundary without
        // waiting for provider stop. Original source must now be readable.
        await page.evaluate(item=>window.test.printedUpsert(item),make(prefix+sentinel+partial+'xxxx'));
        await row.getByText(/CAP_BOUNDARY_FIXTURE/).first().waitFor({timeout:4000});
        assert.equal(await row.locator('.ht-printed-tool').count(),0);
        assert.equal(await row.locator('.ht-printed-tool-pending').count(),0);
        const tooLarge=makePayload(8193,char,true);
        assert.equal(Buffer.byteLength(sentinel+tooLarge+']'),8193);
        await page.evaluate(item=>window.test.printedTool([item],true),make(prefix+sentinel+tooLarge+']'));
        await row.getByText(/CAP_BOUNDARY_FIXTURE/).first().waitFor({timeout:4000});
        assert.equal(await row.locator('.ht-printed-tool').count(),0);
      }
      // Trailing whitespace belongs to an unfinished physical line. It is
      // not discounted until the complete outer ] exists.
      const partial=makePayload(8189,'x',false);
      await page.evaluate(item=>window.test.printedTool([item],true),make(prefix+sentinel+partial+'    '));
      await row.getByText(/CAP_BOUNDARY_FIXTURE/).first().waitFor({timeout:4000});
      assert.equal(await row.locator('.ht-printed-tool-pending').count(),0);
    });
    await check('printed-tool-stream-lifecycle-closed-suffix', async () => {
      const prefix='已记录 A。😀\n接下来还需要核实 B：\n';
      const make=text=>({type:'assistant',id:911,ts:0,text});
      const row=page.locator('[data-item-id="911"]');
      const json=JSON.stringify({command:'CAP_SUFFIX_FIXTURE quoted } ] [ { " and \\ escaped'});
      const object='[Called tool bash with '+json;
      const valid=object+']';
      // Literal brackets, braces and escaped quotes inside JSON strings
      // must not be confused with the end of the printed protocol.
      for(const text of [object.slice(0,object.indexOf('} ]')+4),object,valid]) {
        await page.evaluate(item=>window.test.printedTool([item],true),make(prefix+text));
        await row.getByText(/已记录 A/).waitFor();
        await settle();await page.waitForTimeout(250);
        assert.equal((await row.innerText()).includes('CAP_SUFFIX_FIXTURE'),false);
        await page.evaluate(item=>window.test.printedUpsert(item),make(prefix+text+'\n'));
        if(text===valid) {
          // Blank lines after a full record do not invalidate the host shape.
          await settle();
          assert.equal((await row.innerText()).includes('CAP_SUFFIX_FIXTURE'),false);
        }
      }
      for(const suffixBase of [object,valid]) {
        await page.evaluate(item=>window.test.printedTool([item],true),make(prefix+suffixBase));
        await row.getByText(/已记录 A/).waitFor();
        await page.evaluate(item=>window.test.printedUpsert(item),make(prefix+suffixBase+' 后续普通文字'));
        await row.getByText(/后续普通文字/).first().waitFor({timeout:4000});
        assert.equal(await row.locator('.ht-printed-tool-pending').count(),0);
        assert.equal(await row.locator('.ht-printed-tool').count(),0);
      }
      // A definite malformed closed object or an incomplete record ending
      // its physical line cannot acquire a host marker. Show the raw text.
      for(const raw of [
        '[Called tool bash with {"command":"CAP_SUFFIX_FIXTURE",}]',
        '[Called tool bash with {"command":"CAP_SUFFIX_FIXTURE"\n',
        '[Called tool bash with {"command":"CAP_SUFFIX_FIXTURE"}\n',
      ]) {
        await page.evaluate(item=>window.test.printedTool([item],true),make(prefix+raw));
        await row.getByText(/CAP_SUFFIX_FIXTURE/).first().waitFor({timeout:4000});
        assert.equal(await row.locator('.ht-printed-tool').count(),0);
      }
    });
    await check('printed-tool-stream-lifecycle-thought-live', async () => {
      const make=text=>({type:'thought',id:911,ts:0,text});
      const prefix='I need to inspect Vega tasks and their outputs.\n';
      const records=[
        '[Called tool mcp with {"op":"describe","server":"vega","tool":"list_targets"}]',
        '[Called tool mcp with {"op":"describe","server":"vega","tool":"send_message"}]',
        '[Called tool mcp with {"op":"describe","server":"vega","tool":"read_reply"}]',
        '[Called tool mcp with {"op":"describe","server":"vega","tool":"nova_tasks"}]',
        '[Called tool mcp with {"op":"describe","server":"vega","tool":"nova_result"}]',
        '[Called tool mcp with {"op":"call","server":"vega","tool":"list_targets","arguments":{}}]',
        '[Called tool bash with {"command":"git status; printf THOUGHT_RAW_FIXTURE","timeout":60}]',
      ];
      const raw=records.join('\n')+'\n';
      for(const width of [390,1280]) {
        await page.setViewportSize({width,height:800});
        await page.evaluate(item=>window.test.printedTool([item],true),make(prefix));
        const turn=page.locator('.html-turn').last();
        const fold=turn.locator('.ht-process-fold');
        await fold.waitFor();
        const noLeaks=async()=>{
          await settle();await page.waitForTimeout(250);
          assert.equal((await turn.innerText()).includes('[Called tool'),false,'printed protocol must not leak in live thought preview or expanded thought');
          for(const title of await turn.locator('.ht-live-preview').evaluateAll(els=>els.map(e=>e.getAttribute('title')))) {
            assert.ok(!title?.includes('[Called tool'),'hover preview must not leak raw arguments');
          }
        };
        // Split inside the first actual provider sentinel while the normal
        // thought is visible in the compact live preview.
        for(const end of [1,5,12,19,30,raw.indexOf('send_message')+5,raw.length]) {
          await page.evaluate(item=>window.test.printedUpsert(item),make(prefix+raw.slice(0,end)));
          await noLeaks();
        }
        await fold.click();
        const thought=turn.locator('[data-item-id="911"]');
        await thought.waitFor();
        if(!await thought.locator('.ht-thought-body').isVisible())await thought.locator('.ht-thought-fold').click();
        await thought.getByText(/I need to inspect Vega tasks/).waitFor();
        await noLeaks();
        const card=thought.locator('.ht-printed-thought');
        await card.waitFor();
        assert.equal(await card.count(),1,'all complete printed lines share one quiet disclosure');
        assert.match(await card.innerText(),/非执行记录/);
        await card.getByRole('button').click();
        assert.equal(await card.locator('pre').textContent(),raw);
        await card.getByRole('button').click();
        await noLeaks();
        const after='The actual evidence must come from formal tool results.';
        await page.evaluate(item=>window.test.printedUpsert(item),make(prefix+raw+after));
        await thought.getByText(/The actual evidence/).waitFor();
        await noLeaks();
        // A structured MCP result remains a distinct real tool card.
        await page.evaluate(()=>window.test.printedAppend({type:'tool',id:912,ts:0,kind:'other',title:'Lyra / mcp',
          toolCallId:'actual-mcp',status:'completed',locations:[],
          content:[{type:'content',content:{type:'text',text:'ACTUAL_MCP_RESULT_FIXTURE'}}]}));
        const actual=turn.locator('[data-item-id="912"]');
        await actual.waitFor();
        assert.equal(await actual.getAttribute('data-status'),'completed');
        await actual.locator('.ht-tool-line').click();
        await actual.getByText(/ACTUAL_MCP_RESULT_FIXTURE/).waitFor();
        assert.equal(await card.count(),1);
      }
      await page.setViewportSize({width:1280,height:800});
    });
    await check('printed-tool-stream-lifecycle-thought-history', async () => {
      const make=text=>({type:'thought',id:911,ts:0,text});
      const thoughtPrefix='I should check the current task outputs.\n';
      const raw='[Called tool mcp with {"op":"call","server":"vega","tool":"list_targets","arguments":{}}]\n'
        +'[Called tool bash with {"command":"git status; printf THOUGHT_HISTORY_RAW","timeout":60}]\n';
      const suffix='Normal reasoning remains visible.';
      const original=thoughtPrefix+raw+suffix;
      const openThought=async()=>{
        const turn=page.locator('.html-turn').last();
        const turnFold=turn.locator('.ht-turn-fold');
        if(await turnFold.isVisible()&&await turnFold.getAttribute('aria-expanded')==='false')await turnFold.click();
        const fold=turn.locator('.ht-process-fold');
        if(await fold.getAttribute('aria-expanded')==='false')await fold.click();
        const row=turn.locator('[data-item-id="911"]');
        if(await row.locator('.ht-thought-fold').getAttribute('aria-expanded')==='false')await row.locator('.ht-thought-fold').click();
        return row;
      };
      // Exact older persisted Thought has no optional host marker, yet its
      // completed process UI remains human readable on a fresh replay.
      await page.evaluate(item=>window.test.printedTool([JSON.parse(JSON.stringify(item))]),make(original));
      let row=await openThought();
      await row.getByText(/Normal reasoning remains visible/).waitFor();
      assert.equal((await row.innerText()).includes('[Called tool'),false,'historical completed thought must not show the printed record by default');
      let card=row.locator('.ht-printed-thought');
      await card.getByRole('button').click();
      assert.equal(await card.locator('pre').textContent(),raw);
      await card.getByRole('button').click();
      await page.evaluate(()=>window.test.search(911,'THOUGHT_HISTORY_RAW'));
      await card.locator('pre').getByText(/THOUGHT_HISTORY_RAW/).waitFor();
      assert.equal(await card.getByRole('button').getAttribute('aria-expanded'),'true');
      // Intentionally quoted examples, code fences, inline and malformed
      // text are not presented as execution and not hidden by the projection.
      for(const ordinary of [
        'Here is an example of the protocol:\n'+raw,
        'Quoted source follows:\n> '+raw.replaceAll('\n','\n> '),
        'Example:\n~~~text\n'+raw+'~~~',
        'In the raw log the text is '+raw.trim().replaceAll('\n',' ; '),
        'Reference text:\n[Called tool bash with {"command":"THOUGHT_HISTORY_RAW",}]',
      ]) {
        await page.evaluate(item=>window.test.printedTool([item]),make(ordinary));
        row=await openThought();
        await row.getByText(/THOUGHT_HISTORY_RAW/).first().waitFor();
        assert.equal(await row.locator('.ht-printed-thought').count(),0);
      }
      // Live partial prefix bounded and cancelled without becoming a valid
      // record: it is ordinary raw text on completed history, never discarded.
      const partial='I need to check something.\n[Called tool mcp with {"op":"call","tool":"THOUGHT_HISTORY_RAW"';
      await page.evaluate(item=>window.test.printedTool([item],true),make(partial));
      row=await openThought();
      assert.equal((await row.innerText()).includes('THOUGHT_HISTORY_RAW'),false);
      await page.evaluate(()=>window.test.printedFinish('cancelled'));
      row=await openThought();
      await row.getByText(/THOUGHT_HISTORY_RAW/).first().waitFor();
      assert.equal(await row.locator('.ht-printed-thought').count(),0);
    });
    await check('printed-tool-stream-lifecycle-thought-literal-leads', async () => {
      const make=text=>({type:'thought',id:911,ts:0,text});
      const raw='[Called tool mcp with {"op":"call","server":"vega","tool":"LITERAL_MCP_RECORD","arguments":{}}]\n'
        +'[Called tool bash with {"command":"printf LITERAL_BASH_RECORD","timeout":60}]\n';
      const openThought=async()=>{
        const turn=page.locator('.html-turn').last();
        const turnFold=turn.locator('.ht-turn-fold');
        if(await turnFold.isVisible()&&await turnFold.getAttribute('aria-expanded')==='false')await turnFold.click();
        const fold=turn.locator('.ht-process-fold');
        if(await fold.getAttribute('aria-expanded')==='false')await fold.click();
        const row=turn.locator('[data-item-id="911"]');
        if(await row.locator('.ht-thought-fold').getAttribute('aria-expanded')==='false')await row.locator('.ht-thought-fold').click();
        return row;
      };
      const visibleLiteral=async(row,label)=>{
        await settle();
        // Valid JSON matters: malformed records already fail the structural
        // predicate and cannot prove correct handling of an explicit quote.
        await row.getByText(/LITERAL_MCP_RECORD/).first().waitFor({timeout:4000});
        await row.getByText(/LITERAL_BASH_RECORD/).first().waitFor({timeout:4000});
        const shown=await row.innerText();
        assert.ok(shown.includes(label),'explicit literal lead remains visible');
        assert.ok(shown.includes('[Called tool mcp')&&shown.includes('[Called tool bash'),'valid quoted protocol wording stays visible');
        assert.equal(await row.locator('.ht-printed-thought').count(),0,'explicit quoted examples are ordinary text');
      };
      for(const label of ['原文：','例如：','比如：','参考原文：','Reference text:','For instance:']) {
        const source=label+'\n'+raw;
        await page.evaluate(item=>window.test.printedTool([item],true),make(label+'\n'));
        let row=await openThought();
        await page.evaluate(item=>window.test.printedUpsert(item),make(label+'\n'+raw.slice(0,18)));
        await settle();
        await page.evaluate(item=>window.test.printedUpsert(item),make(source));
        await visibleLiteral(row,label);
        await page.evaluate(()=>window.test.printedFinish('end_turn'));
        row=await openThought();await visibleLiteral(row,label);
        await page.evaluate(item=>window.test.printedTool([item]),make(source));
        row=await openThought();await visibleLiteral(row,label);
      }
      // These ordinary prospective sentences have the same words, but they
      // are not explicit standalone literal labels. Do not exempt them from
      // the exact mixed printed-record disclosure.
      for(const label of ['我还需要查原文来核实实际结果：','I should look up the reference text first:']) {
        await page.evaluate(item=>window.test.printedTool([item],true),make(label+'\n'+raw));
        let row=await openThought();
        await row.locator('.ht-printed-thought').waitFor();
        assert.ok((await row.innerText()).includes(label));
        assert.equal((await row.innerText()).includes('LITERAL_MCP_RECORD'),false);
        assert.equal((await row.innerText()).includes('LITERAL_BASH_RECORD'),false);
        await row.locator('.ht-printed-thought button').click();
        assert.equal(await row.locator('.ht-printed-thought pre').textContent(),raw);
        await row.locator('.ht-printed-thought button').click();
        await page.evaluate(()=>window.test.printedFinish('end_turn'));
        row=await openThought();
        await row.locator('.ht-printed-thought').waitFor();
        assert.equal((await row.innerText()).includes('LITERAL_MCP_RECORD'),false);
      }
    });
    await check('printed-tool-legacy-compat', async () => {
      // Run this explicit compatibility check with --revision pointing at
      // the previous UI. The old renderer ignores the unknown field, keeps
      // its original single assistant and displays the complete raw source.
      const prefix='旧客户端原文\n接下来读取 B：\n';
      const raw='[Called tool read with {"path":"LEGACY_COMPAT_RAW"}]\n';
      const text=prefix+raw;
      const item={type:'assistant',id:911,ts:0,text,printedTool:{version:1,suffixStartUtf16:prefix.length,
        sourceUtf16Len:text.length,sourceSha256:createHash('sha256').update(text).digest('hex'),recoveryRequested:true}};
      if (!revision) return; // This scenario tests the explicit old archive only.
      for (const width of [390,1280]) {
        await page.setViewportSize({width,height:800});
        await page.evaluate(item=>window.test.printedTool([item]),item);
        await waitText('LEGACY_COMPAT_RAW');
        assert.equal(await page.locator('[data-item-id="911"]').count(),1);
        assert.equal(await page.locator('.ht-printed-tool').count(),0);
        assert.ok((await page.locator('[data-item-id="911"]').innerText()).includes('LEGACY_COMPAT_RAW'));
        await screenshot('printed-tool-legacy-'+width);
      }
      await page.setViewportSize({width:1280,height:800});
    });
    await check('streaming-tool-preview', async () => {
      // The first trim starts between the two halves of this emoji.
      const text = 'a'.repeat(511) + '😀' + 'b'.repeat(1023);
      await page.evaluate(text => window.test.loadToolStream(text), text);
      await settle();
      const result = await page.evaluate(async text => {
        const icons = [...document.querySelectorAll('.ht-tool-icon svg')];
        const last = () => document.querySelector('.ht-live-lines').lastElementChild;
        const line = last();
        const start = line.textContent;
        for (let i = 1; i <= 8; i++) {
          window.test.updateToolStream(6, {text: text + 'more '.repeat(i * 200) + 'end-' + i});
          await new Promise(requestAnimationFrame);
        }
        return { count: icons.length, stable: icons.every(icon => icon.isConnected), sameLine: line === last(),
          start, tail: last().textContent, title: document.querySelector('.ht-live-preview').title };
      }, text);
      assert.equal(result.count, 4);
      assert.ok(result.stable && result.sameLine, 'text updates must retain sibling tool icons and preview rows');
      assert.ok(result.start.startsWith('😀'), 'preview must not split a surrogate pair');
      assert.ok(result.tail.length <= 1536 && result.tail.endsWith('end-8'), 'long preview must keep a bounded, current suffix');
      const full = text + 'more '.repeat(1600) + 'end-8';
      assert.ok(result.title.endsWith(full), 'hover retains the complete source line');
      await page.evaluate(() => window.test.updateToolStream(2, {status:'failed',title:'read retry failed'}));
      await settle();
      const tool = page.locator('.ht-tool[data-item-id="2"]');
      assert.equal(await tool.getAttribute('data-status'), 'failed');
      assert.equal(await tool.locator('.ht-tool-title').textContent(), 'read retry failed');
      await page.locator('.ht-thought-fold').click();
      await settle();
      assert.equal(await page.locator('.ht-thought-body .markdown p').textContent(), full);
    });
    await check('streaming-thought-fold', async () => {
      for (const text of ['thinking preview', 'first line\nthinking preview']) {
        await page.evaluate(text => window.test.loadThought(text), text);
        await waitText('thinking preview');
        await settle();
        const fold = page.locator('.ht-process-fold');
        for (const [selector, delta, expanded] of [
          ['.ht-live-line', ' delta', true],
          ['.ht-live-chevron svg', ' delta', false],
          ['.ht-live-chevron svg', '\nnew thinking line', true],
          ['.ht-live-line', '\nnext thinking line', false],
        ]) {
          const box = await fold.locator(selector).last().boundingBox();
          assert.ok(box, `${selector} must be visible`);
          await page.mouse.move(box.x + Math.min(10, box.width / 2), box.y + box.height / 2);
          await page.mouse.down();
          // Deliver a stream delta between the native press and release, not a synthetic click.
          await page.evaluate(delta => window.test.appendThought(delta), delta);
          await settle();
          await page.mouse.up();
          await settle();
          assert.equal(await fold.getAttribute('aria-expanded'), String(expanded),
            `one click on ${selector} must toggle despite a stream delta (${JSON.stringify(delta)})`);
        }
        await fold.focus();
        await page.keyboard.press('Enter');
        await settle();
        assert.equal(await fold.getAttribute('aria-expanded'), 'true', 'keyboard expansion still works');
        await page.keyboard.press('Space');
        await settle();
        assert.equal(await fold.getAttribute('aria-expanded'), 'false', 'keyboard collapse still works');
      }
    });
    for (const theme of ['ink-dark', 'ink-light']) for (const width of [1280, 980]) {
      await check(`visual-${theme}-${width}`, async () => {
        await page.setViewportSize({ width, height: 800 });
        await page.evaluate(theme => { document.documentElement.dataset.theme=theme;window.test.visual(); }, theme);
        await waitText('answer-end-2');
        await settle();
        await page.evaluate(() => window.test.bottom());
        await waitBottom();
        await screenshot(`${theme}-${width}`);
        await page.evaluate(() => window.test.rich());
        await page.evaluate(() => window.test.jump(0));
        await waitText('请检查变更');
        await settle();
        await screenshot(`rich-${theme}-${width}-top`);
        await page.evaluate(() => window.test.bottom());
        await waitText('rich-end');
        await waitBottom();
        await screenshot(`rich-${theme}-${width}-bottom`);
      });
    }
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.evaluate(() => document.documentElement.dataset.theme='ink-dark');
    for (const count of [2000, 4000]) await check(`long-session-${count}`, async () => {
      await page.evaluate(count => window.test.load(count), count);
      await waitText(`answer-end-${count - 1}`);
      await waitBottom();
      await settle();
      const loaded = await stats();
      checkBounded(loaded, `${count}/initial`);
      assert.ok(loaded.reads < 100, `Offscreen history eagerly read: ${loaded.reads}/${count}`);
      report.scenarios.push({ name: `load-${count}`, ...summarize(loaded) });
      assert.equal(await page.locator('#fixture canvas').count(), 0, 'Loaded HTML transcript must remain canvas-free');
      assert.ok(loaded.rows > 0 && loaded.rows < count, 'Real DOM turns must be mounted and virtualized');
      assert.ok(await page.locator('.html-transcript-row').filter({ hasText: `answer-${count - 1}` }).count(), 'Visible answer must exist as DOM text');
      await screenshot(`${count}-bottom`);
      for (const index of [0, Math.floor(count / 2), count - 1]) await check(`jump-${count}-${index}`, async () => {
        await page.evaluate(index => window.test.jump(index), index);
        await waitText(`round-${index}`);
        await settle();
        const jumped = await stats();
        if (index !== count - 1) assert.equal(jumped.active, index, 'Jump must retain exact group anchor');
        checkBounded(jumped, `${count}/jump-${index}`);
      });
      const metrics = await page.evaluate(() => window.test.scrollFrames());
      report.scenarios.push({ name: `scroll-${count}`, ...summarize(metrics) });
      checkBounded(metrics, `${count}/scroll`);
      checkFrames(metrics, `${count}/scroll`);
      await page.evaluate(count => window.test.jump(count / 2), count);
      await waitText(`round-${count / 2}`);
      await settle();
      await screenshot(`${count}-middle`);
    });

    await check('stream-follow-and-browse', async () => {
    if (selectedChecks.length) { await page.evaluate(() => window.test.load(2000)); await waitText('answer-end-1999'); }
    await page.evaluate(() => window.test.bottom());
    await waitBottom();
    const beforeStream = await stats();
    await page.evaluate(() => window.test.startStream());
    await page.waitForFunction(() => window.test.stats().streamTicks >= 12);
    await waitBottom();
    assert.ok((await stats()).max > beforeStream.max, 'Streaming fixture must actually grow');
    const bounds = await page.locator('#fixture').boundingBox();
    await page.mouse.move(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
    await page.mouse.wheel(0, -900);
    await page.waitForFunction(() => window.test.stats().max - window.test.stats().top > 100);
    await settle();
    const browsing = await stats();
    await page.waitForFunction(n => window.test.stats().streamTicks >= n + 12, browsing.streamTicks);
    const streamed = await stats();
    assert.ok(streamed.parentPins>0 && streamed.parentUserScrolls>0,'Parent pin/scroll integration was not exercised');
    assert.equal(streamed.stickToBottom,false,'Parent bottom-follow did not cancel on upward browse');
    assert.ok(Math.abs(streamed.top - browsing.top) <= limits.anchorPx, `Streaming stole free-browse scroll: ${browsing.top} -> ${streamed.top}`);
    await page.evaluate(() => window.test.stopStream());
    await screenshot('stream-free-browse');
    });
    await page.evaluate(() => window.test.stopStream());

    for(const [above,width] of [[false,1280],[true,1280],[true,390]]) await check(above?(width===390?'native-downward-wheel-upper-tool-growth-mobile':'native-downward-wheel-upper-tool-growth'):'native-downward-wheel-stream-race',async()=>{
      const name=above?(width===390?'native-downward-wheel-upper-tool-growth-mobile':'native-downward-wheel-upper-tool-growth'):'native-downward-wheel-stream-race';
      await page.setViewportSize({width,height:800});
      await page.evaluate(mobile=>{if(mobile)document.documentElement.dataset.mobile='1';else delete document.documentElement.dataset.mobile;},width===390);
      const trace=[];
      await page.evaluate(above=>window.test.downScrollRace(above),above);
      await settle();
      await waitBottom();
      const bounds=await page.locator('#fixture').boundingBox();
      await page.mouse.move(bounds.x+bounds.width/2,bounds.y+bounds.height/2);
      // A native user browse away from the growing bottom first, then only
      // downward wheel input while same-group thought/tool updates continue.
      await page.mouse.wheel(0,-3600);
      await page.waitForFunction(()=>{const s=window.test.stats();return s.max-s.top>2000&&!s.stickToBottom;});
      await settle();
      await page.evaluate(()=>{
        const host=document.querySelector('.html-transcript'),d=Object.getOwnPropertyDescriptor(Element.prototype,'scrollTop');
        window.__downRace=[];window.__downFrames=[];window.__downPainted=[];window.__downActive=true;
        Object.defineProperty(host,'scrollTop',{get(){return d.get.call(this);},set(value){
          const before=d.get.call(this),max=host.scrollHeight-host.clientHeight;
          d.set.call(this,value);
          window.__downRace.push({before,after:d.get.call(this),max,at:performance.now()});
        },configurable:true});
        function sample(target){
          if(!window.__downActive)return;
          const rect=host.getBoundingClientRect();
          const nodes=[...host.querySelectorAll('p')];
          const visible=nodes.find(p=>p.getBoundingClientRect().bottom>rect.top+12&&p.getBoundingClientRect().top<rect.bottom&&/SCROLL-ROW-\d+/.test(p.textContent));
          const match=visible?.textContent.match(/SCROLL-ROW-(\d+)/);
          target.push({top:host.scrollTop,max:host.scrollHeight-host.clientHeight,line:match?Number(match[1]):null,offset:visible?visible.getBoundingClientRect().top-rect.top:null,toolHeight:host.querySelector('[data-item-id="2002"]')?.getBoundingClientRect().height??null});
        }
        function frame(){
          if(!window.__downActive)return;
          sample(window.__downFrames);
          setTimeout(()=>sample(window.__downPainted),0);
          requestAnimationFrame(frame);
        }
        requestAnimationFrame(frame);
      });
      const start=await stats();
      for(let i=0;i<27;i++){
        if(above&&i===7)await page.evaluate(()=>window.test.growUpperTool());
        await page.mouse.wheel(0,95);
        await page.waitForTimeout(32);
        trace.push(await page.evaluate(()=>({position:window.test.position(),ticks:window.test.stats().streamTicks})));
      }
      await settle();
      const end=await stats();
      const observed=await page.evaluate(()=>{window.__downActive=false;return{writes:window.__downRace,frames:window.__downFrames,painted:window.__downPainted};});
      await page.evaluate(()=>window.test.stopStream());
      const backwardsIn=frames=>frames.filter((f,i)=>i&&f.line!==null&&frames[i-1].line!==null&&f.line<frames[i-1].line);
      const backwards=backwardsIn(observed.painted);
      const transientBackwards=backwardsIn(observed.frames);
      const toolHeights=observed.frames.flatMap(f=>f.toolHeight===null?[]:[f.toolHeight]);
      const toolGrowth=Math.max(0,...toolHeights)-Math.min(...toolHeights);
      report.scenarios.push({name,toolGrowth,start:summarize(start),end:summarize(end),trace,backwards,transientBackwards,writes:observed.writes.filter(x=>x.after<x.before-3),frames:observed.frames,painted:observed.painted});
      assert.ok(observed.painted.length>45,'actual post-frame samples remained exercised');
      if(above)assert.ok(toolGrowth>200,'actual earlier tool height increased by over 200px');
      assert.ok(end.streamTicks>start.streamTicks+5,'active streaming remained exercised');
      assert.ok(end.top>start.top+900,`downward native wheel was lost: ${start.top} -> ${end.top}`);
      assert.ok(!backwards.length,`downward scroll visibly rebounded to earlier thought paragraphs: ${JSON.stringify(backwards.slice(0,6))}`);
      await screenshot(name);
    });
    await page.evaluate(()=>{delete document.documentElement.dataset.mobile;window.__downActive=false;window.test.stopStream();});
    await page.setViewportSize({width:1280,height:800});
    await check('native-upper-tool-growth-idle-reader',async()=>{
      await page.evaluate(()=>{window.test.downScrollRace(true);window.test.pauseThought();});
      await settle();
      await waitBottom();
      const bounds=await page.locator('#fixture').boundingBox();
      await page.mouse.move(bounds.x+bounds.width/2,bounds.y+bounds.height/2);
      await page.mouse.wheel(0,-3600);
      await page.waitForFunction(()=>{const s=window.test.stats();return s.max-s.top>2000&&!s.stickToBottom;});
      await settle();
      const reading=()=>page.evaluate(()=>{
        const host=document.querySelector('.html-transcript'),rect=host.getBoundingClientRect();
        const node=[...host.querySelectorAll('p')].find(p=>p.getBoundingClientRect().bottom>rect.top+12&&p.getBoundingClientRect().top<rect.bottom&&/SCROLL-ROW-\d+/.test(p.textContent));
        return {top:host.scrollTop,line:node?.textContent.match(/SCROLL-ROW-(\d+)/)?.[1],offset:node?node.getBoundingClientRect().top-rect.top:null,
          height:host.querySelector('[data-item-id="2002"]')?.getBoundingClientRect().height};
      });
      const before=await reading();
      await page.evaluate(()=>window.test.growUpperTool());
      await settle();
      await page.waitForTimeout(120);
      const after=await reading();
      report.scenarios.push({name:'native-upper-tool-growth-idle-reader',before,after});
      assert.ok(after.height-before.height>200,'real upper tool body grew');
      assert.ok(before.line,'idle reader anchored to visible paragraph');
      assert.equal(after.line,before.line,'background result changed the idle reading paragraph');
      assert.ok(Math.abs(after.offset-before.offset)<=3,'background result moved idle reading offset');
      assert.ok(Math.abs((after.top-before.top)-(after.height-before.height))<=3,'scroll adjustment must equal actual content above the reader');
      await screenshot('native-upper-tool-growth-idle-reader');
      await page.evaluate(()=>window.test.stopStream());
    });
    await check('resize', async () => {
    if (selectedChecks.length) { await page.evaluate(() => window.test.load(2000)); await waitText('answer-end-1999'); }
    await page.evaluate(() => window.test.jump(1900));
    await waitText('round-1900');
    await settle();
    const anchorBefore = await page.evaluate(() => window.test.anchor());
    await page.setViewportSize({ width: 980, height: 720 });
    await settle();
    assert.equal((await stats()).active, 1900, 'Resize must preserve the active reading group');
    if (anchorBefore) {
      const after = await page.evaluate(() => window.test.anchor());
      assert.equal(after?.index, anchorBefore.index, 'Resize replaced the DOM anchor');
      assert.ok(Math.abs(after.offset - anchorBefore.offset) <= limits.anchorPx, 'Resize changed the DOM anchor offset');
    }
    await screenshot('resized-anchor');
    });
    await page.setViewportSize({ width: 1280, height: 800 });
    await check('first-paint-tail', async () => {
      await page.evaluate(() => window.test.firstPaint());
      await page.waitForFunction(() => window.test.paintedFrames().length>=8);
      const frames=await page.evaluate(() => window.test.paintedFrames());
      report.firstVisibleFrames=frames;
      const first=frames.find(frame=>frame.visible.length);
      assert.ok(first, 'No visible transcript frame sampled');
      assert.ok(first.visible.includes(1999), `First visible frame showed history instead of tail: ${JSON.stringify(first)}`);
      assert.ok(first.max-first.top<=2, 'First visible content frame was not pinned to tail');
    });
    await check('resize-tall-group', async () => {
      await page.evaluate(() => window.test.tall());
      await page.evaluate(() => window.test.search(92,'tall-line-350 stable reading anchor'));
      await page.waitForFunction(() => window.test.highlights().some(hit=>hit.text==='tall-line-350 stable reading anchor'));
      await settle();
      const row=page.locator('[data-group-index="30"]');
      assert.ok((await row.boundingBox()).height>5000,'Tall fixture must exceed 5000px');
      const before=await page.evaluate(() => window.test.highlights()[0]);
      assert.ok(before.top>=0&&before.top<700,'Tall group midpoint was not visible');
      await page.setViewportSize({width:980,height:720});
      await settle();
      const after=await page.evaluate(() => window.test.highlights()[0]);
      assert.equal((await stats()).active,30,'Resize lost the tall group');
      assert.ok(after && Math.abs(after.top-before.top)<=limits.anchorPx,`Resize lost tall-group internal anchor: ${before.top} -> ${after?.top}`);
      await screenshot('resize-tall-group');
    });
    await page.setViewportSize({width:1280,height:800});
    await check('search', async () => {
    await page.evaluate(() => window.test.load(2000)); await waitText('answer-end-1999');
    await page.evaluate(() => window.test.search(3692, 'NEEDLE-1230-TARGET'));
    await waitText('needle-1230-target');
    await settle();
    const hits = await page.evaluate(() => window.test.highlights());
    assert.ok(hits.some(hit => /needle-1230-target/i.test(hit.text)), 'Search must create native CSS Highlight ranges');
    assert.ok(hits.some(hit => hit.top >= 0 && hit.top < 700), 'Search highlight must be in the viewport');
    await screenshot('search');
    });

    await check('session-switch-frames', async () => {
      // Every painted frame after a switch shows only the new session, pinned to its tail with final geometry:
      // no stale rows, no history placeholders swapping in place, no cold image growth after reveal.
      await page.evaluate(() => window.test.load(2000)); await waitText('answer-end-1999'); await waitBottom(); await settle();
      const log = report.switchFrames = {};
      for (const [n, [from, to]] of [['long','next'],['next','short'],['short','long'],['long','images'],['images','long'],['long','images'],['images','deferred'],['deferred','dense'],['dense','markdown'],['markdown','long'],['long','markdown']].entries()) {
        const frames = await page.evaluate(kind => window.test.switchFrames(kind), to);
        log[`${n}:${from}->${to}`] = frames;
        const shown = frames.filter(f => !f.hidden);
        assert.ok(shown.length, `${from}->${to}: never revealed`);
        assert.ok(frames.findIndex(f => !f.hidden) <= frames.findLastIndex(f => f.hidden) + 1, `${from}->${to}: hidden again after reveal`);
        for (const f of frames) assert.ok(!f.stale, `${from}->${to}: stale session text painted ${JSON.stringify(frames)}`);
        for (const f of shown) {
          assert.ok(!f.placeholder, `${from}->${to}: history placeholder painted ${JSON.stringify(frames)}`);
          assert.equal(f.emptyChunks.length, 0, `${from}->${to}: empty Markdown painted ${JSON.stringify(frames)}`);
          assert.ok(f.max - f.top <= 2 && f.gap <= 2 && f.overlap <= 2, `${from}->${to}: unpinned or broken frame ${JSON.stringify(frames)}`);
        }
        assert.ok(shown.every(f => JSON.stringify(f.rows) === JSON.stringify(shown[0].rows) && f.top === shown[0].top && f.max === shown[0].max && f.example === shown[0].example), `${from}->${to}: geometry moved after reveal ${JSON.stringify(frames)}`);
        await settle();
      }
    });

    await check('cold-switch-frames', async () => {
      // Cache-miss switch: the first frame that shows content must already be the final tail geometry.
      await page.evaluate(() => window.test.load(2000)); await waitText('answer-end-1999'); await waitBottom(); await settle();
      const log = report.coldSwitchFrames = {};
      for (const kind of ['long','short','images','markdown']) {
        const frames = await page.evaluate(kind => window.test.coldSwitchFrames(kind), kind);
        log[kind] = frames;
        const shown = frames.filter(f => !f.hidden && f.rows.length);
        assert.ok(shown.length, `${kind}: never revealed`);
        for (const f of shown) assert.ok(f.max - f.top <= 2 && f.gap <= 2 && f.overlap <= 2, `${kind}: unpinned frame ${JSON.stringify(frames)}`);
        assert.ok(shown.every(f => JSON.stringify(f.rows) === JSON.stringify(shown[0].rows) && f.top === shown[0].top && f.max === shown[0].max), `${kind}: geometry moved after data arrived ${JSON.stringify(frames)}`);
      }
    });

    await check('file-links-and-menu', async () => {
      await page.evaluate(() => window.test.fileLinks());
      await waitText('links-end');
      await settle();
      const refs = page.locator('#fixture .md-file-ref');
      // Sanitizing must not drop drive-letter/file:/`name:line` targets or shorten a linked label to its basename.
      assert.deepEqual(await refs.evaluateAll(els => els.map(el => [el.dataset.path, el.dataset.line ?? null])),
        [['D:/proj/src/a.ts', null], ['b.ts', '12'], ['D:/x/c.ts', '3'], ['src/d.ts', '5']]);
      await refs.nth(0).click();
      await refs.nth(1).click();
      assert.deepEqual(await page.evaluate(() => window.test.previews()), [{ path: 'D:/proj/src/a.ts', line: undefined }, { path: 'b.ts', line: 12 }]);
      const menuAt = async (x, y) => {
        await refs.nth(2).evaluate((el, [x, y]) => el.dispatchEvent(new MouseEvent('contextmenu', { clientX: x, clientY: y, button: 2, bubbles: true, cancelable: true })), [x, y]);
        return page.locator('.ctx-menu').evaluate(el => {
          const r = el.getBoundingClientRect(), hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
          return { body: el.parentElement === document.body || el.parentElement?.parentElement === document.body, topmost: el.contains(hit), left: r.left, top: r.top, right: r.right, bottom: r.bottom, w: innerWidth, h: innerHeight };
        });
      };
      const box = await refs.nth(2).boundingBox();
      const menu = await menuAt(box.x + 4, box.y + 4);
      assert.ok(menu.body && menu.topmost, `File menu must be a top-level layer above transcript rows: ${JSON.stringify(menu)}`);
      assert.ok(Math.abs(menu.left - box.x - 4) <= 1 && Math.abs(menu.top - box.y - 4) <= 1, `File menu must open at the pointer: ${JSON.stringify(menu)}`);
      await page.keyboard.press('Escape');
      const edge = await menuAt(1279, 799);
      assert.ok(edge.right <= edge.w && edge.bottom <= edge.h && edge.left >= 0 && edge.top >= 0, `File menu must stay inside the viewport: ${JSON.stringify(edge)}`);
      await page.keyboard.press('Escape');
    });

    await check('session-switch-race', async () => {
    // Replace the thread while the previous session's virtual Markdown gate is still settling.
    await page.evaluate(async () => {
      const switching = window.test.switchFrames('markdown');
      await new Promise(requestAnimationFrame);
      window.test.switchRace();
      await switching;
    });
    await waitText('replacement-0');
    await settle();
    assert.equal((await stats()).active, 0, 'Old session work replaced the new session');
    assert.ok(!(await page.evaluate(() => window.test.text())).includes('round-1230'), 'Stale thread text leaked');
    await screenshot('switch');
    await page.evaluate(() => window.test.cold());
    await settle();
    await page.evaluate(() => window.test.finishCold());
    await waitText('cold-ready-0');
    await waitBottom();
    });

    for (const mode of ['browse', 'bottom']) await check(`tool-fold-images-${mode}`, async () => {
      const index = await page.evaluate(mode => window.test.foldImages(mode), mode);
      await waitText('fold-image-end-' + index);
      if (mode === 'browse') await page.evaluate(index => window.test.jump(index), index);
      await settle();
      await page.locator(`[data-group-index="${index}"] img`).evaluateAll(images => Promise.all(images.map(image => image.decode())));
      await settle();
      const log = [];
      report.scenarios.push({ name: `tool-fold-images-${mode}`, frames: log });
      for (const selector of ['.ht-tool-line', '.ht-process-fold', '.ht-turn-fold']) {
        for (let toggle = 0; toggle < 4; toggle++) {
          const result = await page.evaluate(async ({ index, selector }) => {
            const root = document.querySelector('.html-transcript');
            const row = root.querySelector(`[data-group-index="${index}"]`);
            const button = row.querySelector(selector);
            const images = [...row.querySelectorAll('img')];
            const before = button.getBoundingClientRect().top - root.getBoundingClientRect().top;
            const expanded = button.getAttribute('aria-expanded');
            const frames = [];
            // rAF + task samples the geometry that was just painted, not only the final settled state.
            const sample = async () => {
              await new Promise(resolve => requestAnimationFrame(() => setTimeout(resolve, 0)));
              const coverage = window.test.scrollCoverage();
              frames.push({ top: coverage.top, max: coverage.max, gap: coverage.maxGapPx, overlap: coverage.maxOverlapPx,
                offset: button.getBoundingClientRect().top - root.getBoundingClientRect().top,
                hidden: getComputedStyle(root.querySelector('.html-transcript-space')).visibility === 'hidden',
                sameImages: images.every(image => image.isConnected && image.complete && image.naturalWidth > 0),
                imageTops: images.map(image => image.getBoundingClientRect().top - root.getBoundingClientRect().top) });
            };
            const first = sample();
            button.click();
            await first;
            for (let i = 0; i < 4; i++) await sample();
            return { before, expanded, after: button.getAttribute('aria-expanded'), frames };
          }, { index, selector });
          log.push({ selector, toggle, ...result });
          assert.notEqual(result.after, result.expanded, 'Fixture must actually toggle the detail');
          for (const frame of result.frames) {
            const label = `${mode}/${selector}/${toggle}: ${JSON.stringify(result.frames)}`;
            assert.ok(!frame.hidden && frame.sameImages, `Unrelated images were hidden or remounted: ${label}`);
            assert.ok(frame.gap <= 2 && frame.overlap <= 2, `Fold painted stale row positions: ${label}`);
            if (mode === 'bottom') assert.ok(frame.max - frame.top <= 2, `Fold painted before bottom correction: ${label}`);
            else assert.ok(Math.abs(frame.offset - result.before) <= limits.anchorPx, `Fold moved the reading anchor: ${label}`);
            assert.ok(frame.imageTops.every((top, i) => Math.abs(top - result.frames.at(-1).imageTops[i]) <= 2), `Images moved after the first fold frame: ${label}`);
          }
        }
      }
    });

    // Fold/unfold and search in content that starts outside the collapsed preview.
    for (const kind of ['continuous', 'paragraphs']) await check(`fold-${kind}`, async () => {
      await page.evaluate(kind => window.test.loadFold(kind), kind);
      await page.evaluate(() => window.test.jump(4));
      await waitText('fold-start');
      await settle();
      const collapsed = await stats();
      await page.evaluate(() => window.test.reset());
      await clickLabel('展开完整提示词');
      await page.waitForFunction(() => window.test.expanded(13));
      await page.waitForFunction(max => window.test.stats().max > max + 1000, collapsed.max, { timeout: 60000 });
      await settle();
      const expanded = await stats();
      report.scenarios.push({ name: `expanded-${kind}`, ...summarize(expanded) });
      assert.equal(expanded.active, 4, 'Expansion must not jump to the streaming tail');
      await page.evaluate(() => window.test.search(13, 'fold-search-target'));
      await waitText('fold-search-target');
      await screenshot(`expanded-${kind}`);
      await clickLabel('收起长提示词');
      await page.waitForFunction(() => !window.test.expanded(13));
      await settle();
      assert.equal((await stats()).active, 4, 'Collapse must return to the original group');
      assert.ok(summarize(expanded).frameMaxMs <= limits.frameMaxMs, `Expanded 724k ${kind}: ${summarize(expanded).frameMaxMs.toFixed(1)}ms main-thread gap > ${limits.frameMaxMs}ms`);
    });

    for (const kind of ['continuous', 'paragraphs', 'reply']) await check(`single-${kind}`, async () => {
      await page.evaluate(kind => window.test.loadSingle(kind), kind);
      if (kind !== 'reply') await page.evaluate(() => window.test.jump(0));
      await waitText(kind === 'reply' ? 'huge-reply-end' : 'huge-prompt-start');
      await settle();
      const loaded = await stats();
      report.scenarios.push({ name: `single-${kind}`, ...summarize(loaded) });
      checkBounded(loaded, `single-${kind}`);
      assert.ok(summarize(loaded).frameMaxMs <= 500, `Single ${kind} blocks the main thread`);
      await screenshot(`single-${kind}`);
    });

    const loadMarkdown = async () => {
      await page.evaluate(() => window.test.largeMarkdown());
      await waitText('large-markdown-tail');
      await waitBottom();
      await settle();
      assert.equal(await page.locator('[data-markdown-virtual]').count(), 1, 'Large reply must use the Markdown window');
      checkBounded(await stats(), 'large-markdown/initial');
    };
    const markdownSnapshot = capture => page.evaluate(capture => window.test.markdownSnapshot(capture), !!capture);
    const scrollMarkdown = (index, position) => page.evaluate(({index,position}) => {
      const root=document.querySelector('.html-transcript');
      const chunk=root.querySelector(`[data-markdown-chunk="${index}"]`);
      if (!chunk?.childElementCount) throw Error(`Expected mounted reading chunk ${index}`);
      const blocks=[...chunk.children],block=blocks[Math.floor((blocks.length-1)*position)];
      window.test.scroll(block.getBoundingClientRect().top-root.getBoundingClientRect().top+8);
      return window.test.markdownSnapshot(true);
    }, {index,position});
    const assertMarkdownAnchor = (before, after, label) => {
      assert.ok(before.reading && after.reading?.connected, `${label}: reading block unmounted`);
      assert.equal(after.reading.text, before.reading.text, `${label}: reading block replaced`);
      assert.ok(Math.abs(after.reading.offset-before.reading.offset)<=limits.anchorPx,
        `${label}: chunk ${before.reading.chunk}, inset ${before.reading.inset}, offset ${before.reading.offset} -> ${after.reading.offset}`);
    };
    for (const [name,query] of [
      ['early','markdown-early-unique'], ['middle','markdown-middle-6000'], ['end','markdown-end-unique'],
      ['inline','markdown-middle-6000 alpha bold emphasis code omega'],
    ]) await check(`large-markdown-search-${name}`, async () => {
      await loadMarkdown();
      if (name==='end') {
        await page.evaluate(() => window.test.jump(0));
        await waitText('markdown-paragraph-0 ');
        await settle();
      }
      assert.ok(!(await page.evaluate(() => window.test.text())).includes(query), `${name}: search fixture must start with a hidden match`);
      await page.evaluate(query => window.test.search(2,query), query);
      await page.waitForFunction(query => window.test.highlights().some(hit=>hit.text===query), query);
      await settle();
      const hits=await page.evaluate(() => window.test.highlights());
      const state=await markdownSnapshot(true),metrics=await stats();
      report.scenarios.push({name:`large-markdown-search-${name}`,query,hits,...state,...summarize(metrics)});
      assert.equal(hits.filter(hit=>hit.text===query).length,1, `${name}: expected one unique native highlight`);
      assert.ok(hits.some(hit=>hit.text===query&&hit.top>=0&&hit.top<700), `${name}: hidden chunk match is still offscreen: ${JSON.stringify(hits)}`);
      assert.ok(state.mounted.length<state.chunks, `${name}: search mounted every chunk`);
      checkBounded(metrics, `large-markdown/search-${name}`);
      await screenshot(`large-markdown-search-${name}`);
    });
    await check('large-markdown-scroll-anchor', async () => {
      await loadMarkdown();
      await page.evaluate(() => window.test.search(2,'markdown-middle-6000'));
      await page.waitForFunction(() => window.test.highlights().some(hit=>hit.text==='markdown-middle-6000'));
      await settle();
      await page.evaluate(() => document.querySelector('[data-markdown-virtual]').dispatchEvent(new CustomEvent('markdown-reveal',{detail:{query:''}})));
      await settle();
      const initial=await markdownSnapshot(true),trace=[];
      assert.ok(initial.reading?.chunk>0, 'Scroll must start in a deep Markdown chunk');
      report.scenarios.push({name:'large-markdown-scroll-anchor',trace});
      let index=initial.reading.chunk,loads=0,unloads=0;
      for (const direction of [1,1,1,-1,-1,-1]) {
        const previous=await markdownSnapshot();
        const before=await scrollMarkdown(index,direction>0?1:0);
        await settle();
        const after=await markdownSnapshot(),metrics=await stats();
        loads+=after.mounted.filter(n=>!previous.mounted.includes(n)).length;
        unloads+=previous.mounted.filter(n=>!after.mounted.includes(n)).length;
        trace.push({direction,before,after,...summarize(metrics)});
        assertMarkdownAnchor(before,after, 'Adjacent chunk load/unload moved the reading block');
        checkBounded(metrics,'large-markdown/scroll');
        index+=direction;
      }
      assert.ok(loads>0&&unloads>0, `Scroll did not exercise both loading and unloading: ${loads}/${unloads}`);
      await screenshot('large-markdown-scroll-anchor');
    });
    await check('large-markdown-resize-anchor', async () => {
      await loadMarkdown();
      await page.evaluate(() => window.test.search(2,'markdown-middle-6000'));
      await page.waitForFunction(() => window.test.highlights().some(hit=>hit.text==='markdown-middle-6000'));
      await settle();
      const initial=await markdownSnapshot(true);
      assert.ok(initial.reading?.chunk>0, 'Resize must start in a deep Markdown chunk');
      await scrollMarkdown(initial.reading.chunk,.75);
      await settle();
      const before=await markdownSnapshot(true),trace=[];
      assert.ok(before.reading.inset>800, 'Resize must exercise an internal block, not the chunk boundary');
      report.scenarios.push({name:'large-markdown-resize-anchor',before,trace});
      try {
        for (const width of [760,1280]) {
          await page.setViewportSize({width,height:720});
          await settle();
          const after=await markdownSnapshot(),metrics=await stats();
          trace.push({width,after,...summarize(metrics)});
          assertMarkdownAnchor(before,after,'Resize lost deep-chunk reading anchor');
          checkBounded(metrics,'large-markdown/resize');
        }
        await screenshot('large-markdown-resize-anchor');
      } finally { await page.setViewportSize({width:1280,height:800}); }
    });
    await check('large-markdown-stream-tail', async () => {
      await loadMarkdown();
      const initial=await stats();
      try {
        await page.evaluate(() => window.test.startStream());
        await page.waitForFunction(() => window.test.stats().streamTicks>=12);
        await waitBottom();
        const tail=await stats();
        report.scenarios.push({name:'large-markdown-stream-tail',...summarize(tail)});
        assert.ok(tail.max>initial.max,'Large Markdown streaming must grow the tail');
        checkBounded(tail,'large-markdown/stream-tail');
        await page.evaluate(() => window.test.search(2,'markdown-middle-6000'));
        await page.waitForFunction(() => window.test.highlights().some(hit=>hit.text==='markdown-middle-6000'));
        await settle();
        const before=await markdownSnapshot(true),browsing=await stats();
        await page.waitForFunction(n => window.test.stats().streamTicks>=n+12,browsing.streamTicks);
        const after=await markdownSnapshot(),streamed=await stats();
        report.scenarios.push({name:'large-markdown-stream-browse',before,after,...summarize(streamed)});
        assert.equal(streamed.stickToBottom,false,'Large Markdown tail stole free-browse mode');
        assertMarkdownAnchor(before,after,'Streaming tail moved the middle reading block');
        checkBounded(streamed,'large-markdown/stream-browse');
      } finally { await page.evaluate(() => window.test.stopStream()); }
      const completed=await stats();
      await page.evaluate(() => window.test.bottom());
      await waitText(`stream-${completed.streamTicks}`);
      await waitBottom();
      await settle();
      checkBounded(await stats(),'large-markdown/stream-complete');
      await screenshot('large-markdown-stream-tail');
    });

    await check('editing', async () => {
    // Exercise the actual editor without submitting a message or invoking the backend.
    await page.evaluate(() => window.test.load(30));
    await page.evaluate(() => window.test.jump(10));
    await waitText('round-10');
    await settle();
    await openEditor(10);
    const editor = page.locator('#fixture textarea');
    await editor.waitFor({ state: 'visible' });
    await editor.fill('edited 中文 😀 draft\nsecond line');
    assert.equal(await editor.inputValue(), 'edited 中文 😀 draft\nsecond line');
    assert.equal((await stats()).focused, true, 'hasFocusedInput must protect editing keyboard input');
    const editingTop = (await stats()).top;
    await editor.press('Home');
    await editor.press('ArrowUp');
    assert.ok(Math.abs((await stats()).top - editingTop) <= limits.anchorPx, 'Editor navigation scrolled the transcript');
    await screenshot('editing');
    await editor.press('Escape');
    await editor.waitFor({ state: 'hidden' });
    await waitText('round-10');
    });

    await check('inline-search', async () => {
      await page.evaluate(() => window.test.inline());
      await page.evaluate(() => window.test.search(2, 'alpha bold omega'));
      await page.waitForFunction(() => window.test.highlights().some(hit => hit.text==='alpha bold omega'));
      const hits=await page.evaluate(() => window.test.highlights());
      assert.ok(hits.some(hit=>hit.top>=0&&hit.top<700), 'Cross-inline highlight is offscreen');
      await screenshot('inline-search');
    });
    for (const kind of ['thought','tool']) await check(`deferred-search-${kind}`, async () => {
      await page.evaluate(kind => window.test.deferred(kind), kind);
      await waitText('answer-end-79');
      assert.equal((await page.evaluate(() => window.test.loadStats())).calls.length,0,'Offscreen deferred history was eagerly requested');
      const id=kind==='tool'?9002:9001, query=kind==='tool'?'deferred-tool-target':'deferred thought target';
      await page.evaluate(({id,query})=>window.test.search(id,query),{id,query});
      await page.waitForFunction(() => window.test.loadStats().pending>0);
      await settle();
      assert.ok((await page.evaluate(() => window.test.loadStats())).calls.flat().includes(id),'Target was not requested');
      await page.evaluate(() => window.test.releaseLoads());
      await page.waitForFunction(query=>window.test.highlights().some(hit=>hit.text===query),query);
      await settle();
      const hits=await page.evaluate(() => window.test.highlights());
      assert.ok(hits.some(hit=>hit.top>=0&&hit.top<700),'Hydrated match must scroll into view, not just highlight hidden content');
      assert.equal((await page.evaluate(() => window.test.loadStats())).hydrationCount,1);
      assert.equal((await stats()).active,30,'Hydration replaced the target reading group');
      await screenshot(`deferred-${kind}`);
    });
    await check('deferred-above-reading-anchor', async () => {
      await page.evaluate(() => {window.test.deferred('above');window.test.jump(30);});
      await page.waitForFunction(() => window.test.loadStats().pending>0);
      await page.evaluate(() => window.test.jump(31));
      await settle();
      const before=await page.evaluate(() => window.test.anchor());
      assert.equal(before?.index,31,'Fixture must browse the group after deferred content');
      await page.evaluate(() => window.test.releaseLoads());
      await page.waitForFunction(() => window.test.loadStats().hydrationCount===1);
      await settle();
      const after=await page.evaluate(() => window.test.anchor());
      assert.equal(after?.index,before.index,'Hydration above reading changed the active group');
      assert.ok(Math.abs(after.offset-before.offset)<=limits.anchorPx,`Hydration above shifted reading offset ${before.offset} -> ${after.offset}`);
      await screenshot('deferred-above-anchor');
    });
    await check('deferred-search-browse-away', async () => {
      await page.evaluate(() => {window.test.deferred('thought');window.test.search(9001,'deferred thought target');});
      await page.waitForFunction(() => window.test.loadStats().pending>0);
      await page.evaluate(() => window.test.jump(40));
      await settle();
      const before=await page.evaluate(() => window.test.anchor());
      await page.evaluate(() => window.test.releaseLoads());
      await settle();
      const after=await page.evaluate(() => window.test.anchor());
      assert.equal(after?.index,before?.index,'Resolved pending search stole later explicit navigation');
    });
    await check('deferred-late-session-switch', async () => {
      await page.evaluate(() => {window.test.deferred('tool');window.test.search(9002,'deferred-tool-target');});
      await page.waitForFunction(() => window.test.loadStats().pending>0);
      await page.evaluate(() => window.test.sameIds('replacement-deferred'));
      await page.evaluate(() => window.test.load(3));
      await page.evaluate(() => window.test.releaseLoads());
      await settle();
      assert.deepEqual(await page.evaluate(() => window.test.highlights()),[],'Late hydration resurrected an abandoned search');
      assert.equal(await page.locator('[data-item-id="9002"]').count(),0,'Abandoned deferred item leaked into new session');
    });
    await check('native-selection-new-session-helper', async () => {
      await page.evaluate(() => window.test.load(3));
      await page.evaluate(() => window.test.jump(1));
      await settle();
      const selected = await page.evaluate(() => {
        const element=document.querySelector('[data-group-index="1"] .ht-user-text');
        const range=document.createRange();range.selectNodeContents(element);
        const selection=window.getSelection();selection.removeAllRanges();selection.addRange(range);
        return {native:selection.toString(),helper:window.test.selectedChatText()};
      });
      assert.deepEqual(selected, { native: 'round-1', helper: 'round-1' }, 'New-session shortcut must receive the native chat selection');
      await screenshot('native-selection');
      await page.evaluate(() => window.test.sameIds('next-thread'));
      await settle();
      assert.equal(await page.evaluate(() => window.test.selectedChatText()), '', 'Old selection leaked into a new session');
    });
    await check('same-ids-edit-and-search', async () => {
      await page.evaluate(() => window.test.load(3));
      await page.evaluate(() => window.test.search(4, 'round-1'));
      await settle();
      await openEditor(1);
      await page.locator('#fixture textarea').fill('OLD SESSION DRAFT');
      await page.evaluate(() => window.test.sameIds('next-thread'));
      await settle();
      assert.equal(await page.locator('#fixture textarea').count(), 0, 'Same indices/item IDs reused old editing state');
      assert.deepEqual(await page.evaluate(() => window.test.highlights()), [], 'Search highlight leaked into new session');
      assert.equal(await page.locator('.transcript-search-hit').count(), 0, 'Old search-hit class leaked');
      await page.evaluate(() => window.test.jump(1));
      await settle();
      await openEditor(1);
      assert.equal(await page.locator('#fixture textarea').inputValue(), 'next-thread round-1', 'New editor resurrected old draft');
      await page.locator('#fixture textarea').press('Escape');
    });
    await check('same-ids-expanded', async () => {
      await page.evaluate(() => window.test.loadFold('paragraphs'));
      await page.evaluate(() => window.test.jump(4));
      await settle();
      await clickLabel('展开完整提示词');
      await page.waitForFunction(() => window.test.expanded(13));
      await page.evaluate(() => window.test.sameIds('next-thread'));
      await page.evaluate(() => window.test.jump(4));
      await settle();
      const fold=page.locator('[data-group-index="4"] button[aria-expanded]').filter({hasText:/提示词/}).first();
      assert.equal(await fold.getAttribute('aria-expanded'), 'false', 'Expanded state for reused item ID leaked across sessions');
    });
    await check('stream-pin-follow', async () => {
      const source = await page.evaluate(() => {
        const NL = String.fromCharCode(10);
        const code = ['~~~js','function drawNearShop(g){','  let x = -60;','  while (x < WORLD_W+60) {','    const w = R(120,260);','    const h = R(110,190);','    drawNearShop(g, x, NEAR_GROUND, w, h);','    x += w + R(6,26);','  }','}','~~~'];
        const paras = ['drawNearShop: 这个是细节重头。','主体墙（深墨）','屋顶（大翘角飞檐）+ 屋脊装饰','二楼窗（木格 + 暖光）','一楼铺面（帘子、柜台、货架、光）','招牌（竖霓虹）','灯笼串'];
        return [...code, '', ...Array.from({ length: 6 }, (_, i) => paras.map(p => p + (i ? ' 第' + (i + 1) + '版' : '')).join(NL + NL)), 'stream-source-end'].join(NL + NL);
      });
      for (const kind of ['answer', 'thought']) {
        await page.evaluate(([source, kind]) => window.test.streamSource(source, 160, 45, kind), [source, kind]);
        await page.evaluate(() => window.test.sampleFold());
        await page.waitForTimeout(3200);
        const log = await page.evaluate(() => { window.test.stopStream(); return window.test.fold().slice(-160); });
        const mid = log.slice(10);
        const overshoot = mid.map(f => f.overshoot);
        const scroll = mid.map(f => f.scroll);
        report.scenarios.push({ name: `stream-pin-${kind}`, frames: mid.length, overshootMax: Math.max(...overshoot), scrollSteps: scroll.filter((v, i) => i && v !== scroll[i - 1]).length });
        // A bottom-pinned transcript must never leave freshly streamed text below the fold, not even one frame.
        assert.ok(mid.length > 60, `stream-pin-${kind}: too few sampled frames (${mid.length})`);
        assert.ok(Math.max(...overshoot) <= 1, `stream-pin-${kind}: streamed text painted ${Math.max(...overshoot)}px below the fold`);
        await screenshot(`stream-pin-${kind}`);
      }
    });
    await check('cold-switch-no-top-eager-load', async () => {
      await page.evaluate(() => { window._topDef = window.test.coldTopDeferred(); });
      await settle();
      await page.evaluate(() => { window._topDef.finish(); delete window._topDef; });
      await waitText('answer-end-79');
      await settle();
      const loadStats = await page.evaluate(() => window.test.loadStats());
      assert.equal(loadStats.calls.length, 0, `Cold switch eagerly requested offscreen top deferred rows: ${JSON.stringify(loadStats.calls)}`);
    });

    await check('switch-deferred-failure-and-loading-overlay', async () => {
      for (const mode of ['reject', 'noop']) {
        await page.evaluate(m => window.test.coldBottomDeferred(m), mode);
        await page.waitForFunction(() => window.test.loadStats().pending > 0);
        await page.waitForFunction(() => window.test.loadingOverlayProbe().hidden === true);
        const whileLoading = await page.evaluate(() => window.test.loadingOverlayProbe());
        assert.ok(whileLoading.scrollTop > 1000, `Expected scrolled bottom during loading: ${JSON.stringify(whileLoading)}`);
        assert.ok(whileLoading.loadingVisible && whileLoading.loadingTop >= 16 && whileLoading.loadingTop <= 36,
          `Loading status must stay inside the viewport instead of scrolling off-screen: ${JSON.stringify(whileLoading)}`);
        assert.equal(whileLoading.spaceTop, 0, `Sticky loading status must not shift transcript space: ${JSON.stringify(whileLoading)}`);
        await page.evaluate(m => m === 'reject' ? window.test.rejectLoads('IPC read failed') : window.test.noopLoads(), mode);
        await page.waitForFunction(() => window.test.loadingOverlayProbe().hidden === false, null, { timeout: 600 });
        const afterSettled = await page.evaluate(() => window.test.loadingOverlayProbe());
        assert.equal(afterSettled.hidden, false, `${mode}: transcript stayed hidden after history load settled`);
        if (mode === 'reject') assert.match(afterSettled.retryText, /加载失败/);
      }
    });

    await check('switch-streaming-long-markdown', async () => {
      await page.evaluate(() => window.test.coldStreamingLongMarkdown());
      try {
        await page.waitForFunction(() => {
          const p = window.test.loadingOverlayProbe();
          return !p.hidden && p.scrollTop > 10000;
        }, null, { timeout: 1000 });
        const coverage = await page.evaluate(() => window.test.scrollCoverage());
        assert.equal((coverage.emptyChunks || []).length, 0, `Revealed with unmounted visible Markdown chunks: ${JSON.stringify(coverage)}`);
        assert.ok(coverage.max - coverage.top <= 4, `Streaming LongMarkdown switch did not stay pinned to bottom: ${JSON.stringify(coverage)}`);
      } finally {
        await page.evaluate(() => window.test.stopStream());
      }
    });

    await check('bottom-wheel-fractional-dpi', async () => {
      // Windows non-integer DPI (e.g. 125%) + fractional container height can make true
      // physical-pixel max scrollTop exceed integer `scrollHeight - clientHeight` by ~0.6–1px.
      // Continuing to wheel down at the bottom must never pull scrollTop back up or oscillate.
      const dsfBrowser = await chromium.launch({
        executablePath: browserPath,
        headless: true,
        args: ['--force-device-scale-factor=1.25'],
      });
      try {
        const dsfPage = await dsfBrowser.newPage({ viewport: { width: 1120, height: 800 } });
        dsfPage.setDefaultTimeout(10000);
        await dsfPage.route('**/*', route => new URL(route.request().url()).origin === `http://127.0.0.1:${port}` ? route.continue() : route.abort());
        await dsfPage.goto(`http://127.0.0.1:${port}/`, { waitUntil: 'load' });
        await dsfPage.waitForFunction(() => window.test?.stats().top !== undefined);
        await dsfPage.evaluate(() => window.test.load(15));
        await dsfPage.waitForFunction(() => window.test?.text().includes('answer-end-14'), { timeout: 15000 });
        await dsfPage.evaluate(async () => { for (let i = 0; i < 8; i++) await new Promise(requestAnimationFrame); });
        await dsfPage.mouse.move(500, 350);
        // Install a scrollTop setter & scroll event probe on the real transcript scroller.
        await dsfPage.evaluate(() => {
          const host = document.querySelector('.html-transcript');
          const desc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
          window.__dsfEvents = [];
          Object.defineProperty(host, 'scrollTop', {
            get() { return desc.get.call(this); },
            set(v) {
              const before = desc.get.call(this);
              desc.set.call(this, v);
              window.__dsfEvents.push({ type: 'set', before, req: v, after: desc.get.call(this) });
            },
            configurable: true,
          });
          host.addEventListener('scroll', () => {
            window.__dsfEvents.push({ type: 'scroll', top: desc.get.call(host) });
          }, { passive: true });
        });
        let exercisedExcess = false;
        const probes = [];
        // Sweep `margin-bottom` 0..3px on `.html-transcript-space` so every `scrollHeight % 4`
        // parity is covered at 1.25x DPI regardless of system font metrics.
        for (const [mt, height, pad] of [['44px', '614.6px', 0], ['44px', '614.6px', 1], ['44px', '614.6px', 2], ['44px', '614.6px', 3]]) {
          await dsfPage.evaluate(([m, h, p]) => {
            const el = document.getElementById('fixture');
            el.style.marginTop = m;
            el.style.height = h;
            const space = document.querySelector('.html-transcript-space');
            space.style.marginBottom = `${p}px`;
          }, [mt, height, pad]);
          await dsfPage.waitForTimeout(50);
          await dsfPage.mouse.wheel(0, -150);
          await dsfPage.waitForTimeout(50);
          await dsfPage.mouse.wheel(0, 300);
          await dsfPage.waitForTimeout(60);
          await dsfPage.evaluate(() => { window.__dsfEvents.length = 0; });
          const startTop = await dsfPage.evaluate(() => window.test.scrollTop());
          for (let i = 0; i < 6; i++) {
            await dsfPage.mouse.wheel(0, 120);
            await dsfPage.waitForTimeout(45);
          }
          const result = await dsfPage.evaluate(() => {
            const host = document.querySelector('.html-transcript');
            const rect = host.getBoundingClientRect();
            return {
              events: window.__dsfEvents,
              stats: window.test.stats(),
              geom: { dpr: window.devicePixelRatio, sh: host.scrollHeight, ch: host.clientHeight, rH: rect.height, top: host.scrollTop, max: host.scrollHeight - host.clientHeight },
            };
          });
          probes.push({ mt, height, pad, ...result.geom });
          if (result.geom.top - result.geom.max > 0.5) exercisedExcess = true;
          const sets = result.events.filter(e => e.type === 'set');
          const scrolls = result.events.filter(e => e.type === 'scroll');
          assert.equal(sets.length, 0, `height=${height} pad=${pad}: unexpected scrollTop pull-back during bottom wheel: ${JSON.stringify(result.events)}`);
          assert.ok(scrolls.length <= 1, `height=${height} pad=${pad}: bottom wheel oscillated (${scrolls.length} scroll events): ${JSON.stringify(result.events)}`);
          assert.ok(result.stats.top >= startTop - 0.01, `height=${height} pad=${pad}: scrollTop moved backward (${startTop} -> ${result.stats.top})`);
          assert.equal(result.stats.bottom, true, `height=${height} pad=${pad}: should remain at bottom`);
          assert.equal(result.stats.stickToBottom, true, `height=${height} pad=${pad}: stickToBottom should remain true`);
        }
        assert.ok(exercisedExcess, `fixture did not hit subpixel excess (trueMax > max + 0.5): ${JSON.stringify(probes)}`);
        // Upward wheel from the true subpixel bottom must still immediately release bottom-stick.
        const beforeUp = await dsfPage.evaluate(() => window.test.scrollTop());
        await dsfPage.mouse.wheel(0, -24);
        await dsfPage.waitForTimeout(80);
        const afterUp = await dsfPage.evaluate(() => window.test.stats());
        assert.ok(afterUp.top < beforeUp, `upward wheel from subpixel bottom did not scroll up: ${beforeUp} -> ${afterUp.top}`);
        assert.equal(afterUp.stickToBottom, false, 'upward wheel from subpixel bottom must release stickToBottom');
      } finally {
        await dsfBrowser.close();
      }
    });
    assert.deepEqual(errors, [], 'Renderer emitted uncaught browser errors');
    report.passed = report.checks.every(check => check.passed || check.skipped);
  } catch (error) {
    report.lastStats = await stats().then(s => ({ ...summarize(s), top: s.top, max: s.max, active: s.active, bottom: s.bottom, streamTicks: s.streamTicks })).catch(() => null);
    report.lastText = await page.evaluate(() => window.test?.text().slice(0, 1200)).catch(() => null);
    await screenshot('failure').catch(() => {});
    throw error;
  } finally {
    report.pageErrors = errors;
    await context.close();
  }
}

let browser;
const reports = [];
try {
  const browserPath = buildOnly ? null : await executable();
  for (const report of [{ passed: false, scenarios: [] }]) {
    reports.push(report);
    let server;
    try {
      const built = await bundle();
      if (buildOnly) { report.passed = true; report.buildOnly = true; continue; }
      const files = new Map(built.outputFiles.map(file => ['/' + path.basename(file.path), file.contents]));
      server = createServer((req, res) => {
        const pathname = new URL(req.url, 'http://localhost').pathname;
        if (pathname === '/') {
          res.setHeader('Content-Type', 'text/html; charset=utf-8');
          res.end('<!doctype html><html data-theme="ink-dark"><head><meta charset="utf-8"><link rel="stylesheet" href="/bundle.css"><style>html,body,#root{margin:0;width:100%;height:100%;overflow:hidden}#fixture{height:calc(100vh - 100px);width:100%;display:flex;min-height:0}*{scroll-behavior:auto!important}</style></head><body><div id="root"></div><script type="module" src="/bundle.js"></script></body></html>');
        } else if (pathname.startsWith('/img-')) {
          // Delayed like an asset:// disk read, so the first switch to an image session is cold.
          setTimeout(() => { res.setHeader('Content-Type', 'image/svg+xml'); res.setHeader('Cache-Control', 'max-age=3600');
            res.end('<svg xmlns="http://www.w3.org/2000/svg" width="240" height="160"><rect width="240" height="160" fill="#41609a"/></svg>'); }, 40);
        } else if (files.has(pathname)) {
          res.setHeader('Content-Type', pathname.endsWith('.css') ? 'text/css' : pathname.endsWith('.js') ? 'text/javascript' : 'application/octet-stream');
          res.end(files.get(pathname));
        } else { res.statusCode = 404; res.end(); }
      });
      await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
      browser ??= await chromium.launch({ executablePath: browserPath, headless: true });
      await run(browser, server.address().port, report, browserPath);
    } catch (error) {
      report.error = error.stack || String(error);
      console.error(report.error);
    } finally {
      if (server) await new Promise(resolve => server.close(resolve));
    }
  }
  const result = { buildOnly, source, selectedChecks, partialCoverage: selectedChecks.length > 0, browserPath, viewport: { width: 1280, height: 800, deviceScaleFactor: 1 }, limits, reports };
  await writeFile(path.join(output, 'results.json'), JSON.stringify(result, null, 2) + '\n');
  if (!buildOnly) {
    const images=(await readdir(output)).filter(name=>name.endsWith('.png')).sort();
    await writeFile(path.join(output,'index.html'),'<!doctype html><meta charset="utf-8"><title>Transcript screenshots</title><style>body{font:14px system-ui;background:#ddd}figure{margin:8px;display:inline-block;width:48%;vertical-align:top}img{width:100%}</style><h1>HtmlTranscript screenshots</h1><p>Read results.json for assertions and partial coverage.</p>'+images.map(n=>'<figure><figcaption>'+n+'</figcaption><img src="'+n+'"></figure>').join(''));
  }
  console.log(JSON.stringify(result, null, 2));
  console.log(`Artifacts: ${output}`);
  if (reports.some(report => !report.passed)) process.exitCode = 1;
} finally {
  await browser?.close();
  if (revision) await rm(sourceRoot, { recursive: true, force: true });
  if (buildOnly && !outputArg) await rm(output, { recursive: true, force: true });
}
