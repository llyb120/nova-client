// Browser regression using production Solid/xterm components and IPC mocks only.
import assert from 'node:assert/strict';
import { access, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { spawn } from 'node:child_process';
import path from 'node:path';
import { chromium } from 'playwright-core';

const fixture = `terminal-home-theme-${process.pid}`;
const output = process.env.TEST_OUTPUT_DIR || 'terminal-home-theme-results';
let server, browser, page;
const report = [];
const record = name => { report.push({ name, passed: true }); console.log(`PASS ${name}`); };
try {
  await mkdir(output, { recursive: true });
  // Guard the real pane, terminal creation and workspace wiring.
  const app = await readFile('src/App.tsx', 'utf8');
  assert.doesNotMatch(app, /HomeTerminalPanel|createHomeTerminalState|homeTerminal|toggleTerminal/);
  assert.match(app, /<PaneColumnsHost/);
  const panes = await readFile('src/components/PaneColumnsHost.tsx', 'utf8');
  assert.match(panes, /<TerminalSessionView/);
  assert.match(panes, /when=\{isTerminal\(\)\}/);
  const panel = await readFile('src/components/WorkspacePanel.tsx', 'utf8');
  assert.doesNotMatch(panel, /WorkspaceTerminal|mode\(\) === "terminal"/);
  const home = await readFile('src/components/HomeView.tsx', 'utf8');
  assert.match(home, /terminalMenuId:\s*terminalId/);
  assert.match(home, /await startNewSession\(profile,/);
  const session = await readFile('src/newSession.ts', 'utf8');
  assert.match(session, /const basePreset = terminalMenu\(terminalMenuId\)/);
  assert.match(session, /const preset = basePreset\.mode === "antigravity"[\s\S]*?: basePreset;/);
  assert.match(session, /return createTerminalThread\(cwd, preset,/);
  assert.match(home, /terminalMenuItems/);
  const settingsModal = await readFile('src/components/SettingsModal.tsx', 'utf8');
  assert.match(settingsModal, /自定义终端菜单/);

  await writeFile(`${fixture}.html`, '<div id="root"></div><script type="module" src="/' + fixture + '.tsx"></script>');
  await writeFile(`${fixture}.tsx`, `
import { render } from '@solidjs/web';
import { flush } from 'solid-js';
import { Show } from 'solid-js';
import TerminalSessionView from './src/components/TerminalSessionView';
import WorkspacePanel from './src/components/WorkspacePanel';
import { workspaceLayout, setWorkspaceLayout, syncWorkspaceOpen } from './src/workspaceLayout';
import { terminalApi, getTerminalGroup } from './src/terminalSessions';
import { state, setState, setTheme, openNewSession } from './src/store';
import { api } from './src/ipc';
import { startNewSession } from './src/newSession';
import './src/app.css';
const created=[],closed=[],writes=[];
terminalApi.create=async(id,threadId,cwd,cols,rows,channel)=>{created.push({id,threadId,cwd});};
terminalApi.close=async id=>{closed.push(id);};
terminalApi.write=async(id,data)=>{writes.push({id,data});};
terminalApi.resize=async()=>{};terminalApi.ack=async()=>{};
api.listWorkspaceDirectory=async()=>({entries:[],truncated:false});
api.reportActivity=async()=>{};
api.listThreads=async()=>JSON.parse(JSON.stringify(state.threads));
api.listProjects=async()=>[];
const requests=[];
api.createTerminalThread=async(cwd,title,terminalConfig)=>{
  requests.push({cwd,title,terminalConfig});
  return {id:'term-preset',title,cwd,agentKind:'lyra',createdAt:1,updatedAt:1,terminalThread:true,terminalConfig,items:[]};
};
flush(() => setState(s => {
  Object.assign(s, {
    currentId:null,
    view:'home',
    homeComposerFocusAt:0,
    items:[],
    cwd:'/project/term',
    title:'终端',
    threads:[
      { id:'term-1', title:'终端', cwd:'/project/term', agentKind:'lyra', createdAt:1, updatedAt:1, running:false, starred:false, unreadTurns:0, terminalThread:true },
      { id:'chat-a', title:'对话 A', cwd:'/project/chat', agentKind:'lyra', createdAt:2, updatedAt:2, running:false, starred:false, unreadTurns:0 },
    ],
    settings:{ terminalInitCommand:'echo global-cmd', terminalFontSize:13, terminalMenuItems:[
      {id:'other',name:'Other',mode:'command',command:'echo other',shell:'',args:[]},
      {id:'plain',name:'Plain Shell',mode:'command',command:'',shell:'',args:[]},
    ] },
  });
}));
setTheme('ink-light');
function Fixture(){
  const currentIsTerminal = () => !!state.threads.find(t => t.id === state.currentId)?.terminalThread;
  const group=()=>state.currentId?getTerminalGroup('thread:'+state.currentId):undefined;
  const active=()=>group()?.tabs().find(t=>t.id===group()?.activeId());
  window.homeTest={created,closed,writes,group,active,requests,
    createPreset:()=>startNewSession(
      {cwd:'/project/term',terminalMenuId:'plain',quote:'',roam:null,agentKind:'lyra',model:'',mode:'build',reasoningEffort:''},
      {text:'draft only',images:[]},
    ),
    layout:()=>({...workspaceLayout}),
    theme:setTheme,newSession:openNewSession,
    openPanel:()=>setWorkspaceLayout({open:true,mode:'files'}),
    route:(id,view='home')=>{
      const meta=state.threads.find(t=>t.id===id);
      setState(s=>{Object.assign(s,{currentId:id,view,cwd:meta?.cwd??'',title:meta?.title??''});});
      syncWorkspaceOpen(id);
    },
    write:text=>new Promise(resolve=>active().terminal.write(text,resolve)),
  };
  return <div style="display:flex;width:100vw;height:100vh">
    <Show when={state.currentId} fallback={<main style="flex:1;min-width:0">Home</main>}>
      <Show when={currentIsTerminal()} fallback={<main style="flex:1;min-width:0;display:flex"><div style="flex:1">Chat</div><Show when={workspaceLayout.open}><WorkspacePanel threadId={state.currentId!} request={null} onClose={()=>setWorkspaceLayout({open:false})}/></Show></main>}>
        <Show keyed when={state.currentId}>{id => <TerminalSessionView threadId={id}/>}</Show>
      </Show>
    </Show>
  </div>;
}
render(()=><Fixture/>,document.getElementById('root')!);
`);
  const port = 16000 + process.pid % 1000;
  server = spawn(process.execPath, ['node_modules/vite/bin/vite.js', '--host', '127.0.0.1', '--port', String(port), '--strictPort'],
    { windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'], env: { ...process.env, NO_COLOR: '1' } });
  await new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error('Vite startup timed out')), 30000);
    server.stdout.on('data', data => { if (data.toString().includes('Local:')) { clearTimeout(timeout); resolve(); } });
    server.stderr.on('data', data => process.stderr.write(data));
    server.once('error', error => { clearTimeout(timeout); reject(error); });
    server.once('exit', code => { clearTimeout(timeout); reject(new Error(`Vite exited: ${code}`)); });
  });
  let executablePath;
  for (const candidate of [process.env.TEST_BROWSER, '/usr/bin/google-chrome', '/usr/bin/chromium', 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe'].filter(Boolean)) {
    try { await access(candidate); executablePath = candidate; break; } catch { /* Try next browser. */ }
  }
  assert.ok(executablePath, 'No test browser found; set TEST_BROWSER.');
  browser = await chromium.launch({ executablePath, headless: true, args: ['--no-sandbox'] });
  page = await browser.newPage({ viewport: { width: 1280, height: 820 } });
  page.setDefaultTimeout(15000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.addInitScript(() => {
    let sequence = 0;
    window.__TAURI_INTERNALS__ = {
      transformCallback: () => ++sequence,
      metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main' } },
    };
    localStorage.setItem('fd:workspaceLayout', JSON.stringify({open:true,mode:'terminal',widthRatio:.38,minimap:true,softWrap:true}));
  });
  await page.goto(`http://127.0.0.1:${port}/${fixture}.html`, { waitUntil: 'networkidle' });
  await page.waitForFunction(() => !!window.homeTest);
  assert.equal(await page.locator('.workspace-terminal').count(), 0);
  assert.equal(await page.evaluate(() => window.homeTest.created.length), 0);
  assert.equal(await page.evaluate(() => window.homeTest.layout().mode), 'files');
  record('legacy terminal mode falls back to files and home never mounts terminal');

  await page.evaluate(() => window.homeTest.route('term-1'));
  await page.waitForFunction(() => window.homeTest.active()?.status() === 'running');
  const first = await page.evaluate(() => window.homeTest.active().id);
  assert.equal(await page.evaluate(() => window.homeTest.created.length), 1);
  assert.equal(await page.evaluate(() => window.homeTest.active().cwd), '/project/term');
  record('terminal session mounts interactive terminal in main view');

  // Spaces with opaque cell backgrounds cover ANSI, indexed and truecolor paths.
  await page.evaluate(() => window.homeTest.write('\x1b[2J\x1b[H\x1b[41m  \x1b[0m\x1b[48;5;202m  \x1b[0m\x1b[48;2;12;150;225m  \x1b[0m\r\nANSI / indexed / truecolor\r\n'));
  const sample = async (theme, background, red) => {
    await page.evaluate(theme => window.homeTest.theme(theme), theme);
    const info = await page.evaluate(() => {
      const surface = document.querySelector('.workspace-terminal-surface');
      const screen = surface.querySelector('.xterm-screen').getBoundingClientRect();
      const tab = window.homeTest.active();
      const cellWidth = screen.width / tab.terminal.cols, cellHeight = screen.height / tab.terminal.rows;
      return { id: tab.id, theme: tab.terminal.options.theme, surface: getComputedStyle(surface).backgroundColor, filter: getComputedStyle(surface).filter,
        footerFilter: getComputedStyle(document.querySelector('.workspace-terminal-status')).filter,
        points: [[screen.left + 8.5 * cellWidth, screen.top + .5 * cellHeight], ...[.75,2.75,4.75].map(col => [screen.left + col * cellWidth, screen.top + .5 * cellHeight])] };
    });
    const png = await page.screenshot({ animations: 'disabled', path: path.join(output, `terminal-${theme}.png`) });
    const pixels = await page.evaluate(async ({base64,points}) => {
      const img = new Image(); img.src = 'data:image/png;base64,' + base64; await img.decode();
      const canvas = document.createElement('canvas'); canvas.width=img.width;canvas.height=img.height;
      const ctx=canvas.getContext('2d');ctx.drawImage(img,0,0);
      return points.map(([x,y])=>Array.from(ctx.getImageData(Math.floor(x),Math.floor(y),1,1).data).slice(0,3));
    }, { base64: png.toString('base64'), points: info.points });
    assert.equal(info.id, first);
    assert.equal(info.theme.background, background);
    assert.equal(info.filter, 'none');
    assert.equal(info.footerFilter, 'none');
    // Xterm now owns each palette. Only background and ANSI red vary with the theme.
    const rgb = hex => Array.from(Buffer.from(hex.slice(1), 'hex'));
    const alpha = theme.startsWith('fate-') ? 0.94 : 0.86;
    const bg = rgb(background);
    assert.equal(info.surface, `rgba(${bg.join(', ')}, ${alpha})`);
    // Transparent cells composite over the window background.
    assert.ok(pixels[0].every((v, i) => Math.abs(v - bg[i]) <= Math.ceil(255 * (1 - alpha))), theme);
    assert.deepEqual(pixels.slice(1), [rgb(red), [255,95,0], [12,150,225]], theme);
    return { ...info, pixels };
  };
  const dark = await sample('ink-dark', '#141821', '#e06c75');
  const light = await sample('ink-light', '#eff3f9', '#c23d46');
  const jeanne = await sample('fate-jeanne', '#fafaff', '#c23d46');
  const alter = await sample('fate-jeanne-alter', '#150f1c', '#ff8299');
  const saber = await sample('fate-saber', '#f7f9ff', '#c23d46');
  const kiritsugu = await sample('fate-kiritsugu', '#121316', '#ff8299');
  const archer = await sample('fate-archer', '#151014', '#ff8299');
  const gilgamesh = await sample('fate-gilgamesh', '#170f09', '#ff8299');
  const assassin = await sample('fate-assassin', '#101225', '#ff8299');
  const lancer = await sample('fate-lancer', '#080f20', '#ff8299');
  const restored = await sample('ink-dark', '#141821', '#e06c75');
  assert.deepEqual(restored.pixels, dark.pixels);
  assert.equal(await page.evaluate(() => window.homeTest.created.length), 1);
  await writeFile(path.join(output,'palette-pixels.json'),JSON.stringify({dark,light,saber,jeanne,alter,kiritsugu,archer,gilgamesh,assassin,lancer,restored},null,2));
  record('Ink and Fate terminal pixels match their palettes, with indexed and truecolor preserved on switch and restore');

  const stable = await page.evaluate(async () => {
    const bar=document.querySelector('.workspace-terminal-status'),before=bar.innerHTML;
    let count=0;const observer=new MutationObserver(records=>count+=records.length);
    observer.observe(bar,{childList:true,characterData:true,attributes:true,subtree:true});
    for(let i=0;i<40;i++) await window.homeTest.write(`\x1b]2;progress ${i}\x07line ${i}\r\n`);
    count+=observer.takeRecords().length;observer.disconnect();
    return {count,same:bar.innerHTML===before,tabs:document.querySelectorAll('.workspace-terminal [role=tab]').length};
  });
  assert.deepEqual(stable,{count:0,same:true,tabs:0});
  record('output and OSC title changes do not mutate the status bar');

  await page.evaluate(() => window.homeTest.route('chat-a'));
  await page.waitForFunction(() => !document.querySelector('.workspace-terminal'));
  await page.evaluate(() => window.homeTest.openPanel());
  await page.waitForSelector('.workspace-panel');
  assert.equal(await page.locator('.workspace-panel').count(), 1);
  assert.equal(await page.locator('.workspace-modes button', { hasText: '终端' }).count(), 0);
  assert.deepEqual(await page.evaluate(() => window.homeTest.closed), []);
  // Exercise the shared new-session path instead of preloading a terminal thread.
  assert.equal(await page.evaluate(() => window.homeTest.createPreset()), 'term-preset');
  assert.deepEqual(await page.evaluate(() => window.homeTest.requests.map(({cwd,title,terminalConfig}) =>
    [cwd, title, terminalConfig.menuItemId, terminalConfig.mode, terminalConfig.initCommand])),
    [['/project/term', 'Plain Shell', 'plain', 'command', '']]);
  await page.waitForFunction(() => window.homeTest.created.at(-1)?.threadId === 'term-preset' && window.homeTest.active()?.status() === 'running');
  assert.equal(await page.evaluate(() => window.homeTest.active().initCommand), '');
  await page.evaluate(() => window.homeTest.route('term-1'));
  await page.waitForFunction(id => window.homeTest.active()?.id === id && !!document.querySelector('.workspace-terminal'), first);
  assert.equal(await page.evaluate(() => window.homeTest.created.length), 2);
  assert.equal(await page.evaluate(() => window.homeTest.active().initCommand), 'echo global-cmd');
  assert.deepEqual(errors, []);
  record('chat sidebar has no terminal tab, custom preset overrides global command, and returning to terminal session retains PTY');

  assert.equal(await page.locator('.terminal-agy-model-picker').count(), 0);
  await page.evaluate(async () => {
    const { api } = await import('/src/ipc.ts');
    const { terminalApi } = await import('/src/terminalSessions.ts');
    const { setState } = await import('/src/store.ts');
    const original = terminalApi.create;
    terminalApi.create = async (...args) => {
      await original(...args);
      return {cliKind:'antigravity', altScreen:true};
    };
    const models = [
      { value:'gemini-4-helium-high', name:'Gemini 4 Helium (High)' },
      // The model ID can be unrelated to its searchable display name.
      { value:'lab/opaque:77@rev2', name:'Gemini 4 Neon (XHigh)' },
    ];
    window.modelSwitches = [];
    let modelLabel = models[0].name;
    api.getTerminalCliState = async () => ({ phase:'idle', modelLabel });
    api.getAgyTerminalTurns = async () => [{prompt:'上一轮',response:'已确认',model:models[0].value}];
    api.getAgyTerminalSwarm = async () => null;
    api.switchAgyTerminalModel = async (tid, sid, model) => {
      window.modelSwitches.push([tid,sid,model]);
      if (model === models[0].value) throw Error('未确认模型');
      return modelLabel = models[1].name;
    };
    setState(s => {
      s.threads.push({ ...s.threads[0], id:'agy', terminalThread:true, agyConversationId:'original',
        terminalConfig:{ mode:'antigravity', model:models[0].value, agyAccountId:'acct' } });
      s.modelOptions.antigravity = {configOptions:[{id:'model',options:models}]};
    });
    await new Promise(r => requestAnimationFrame(r));
    window.homeTest.route('agy');
  });
  const picker = page.locator('.terminal-agy-model-picker button.pill');
  await picker.waitFor();
  await page.locator('.terminal-composer-input').fill('下一条草稿');
  const sid = await page.evaluate(() => window.homeTest.active().id);
  await picker.click();
  const search = page.locator('.sel-pop .sel-search');
  await search.fill('neoN');
  await page.locator('.sel-item').filter({hasText:'Helium'}).waitFor({state:'hidden'});
  assert.equal(await page.locator('.sel-item').count(), 1);
  await search.press('Enter');
  await page.waitForFunction(() => document.querySelector('.terminal-agy-model-picker')?.textContent.includes('Neon'));
  await picker.click();
  await page.locator('.sel-item').filter({hasText:'Helium'}).click();
  await page.waitForFunction(() => window.modelSwitches.length === 2);
  assert.match(await picker.innerText(), /Neon/);
  assert.equal(await page.locator('.terminal-composer-input').inputValue(), '下一条草稿');
  assert.deepEqual(await page.evaluate(async () => {
    const { state } = await import('/src/store.ts');
    const meta = state.threads.find(t => t.id === 'agy');
    return [window.modelSwitches,window.homeTest.active().id,meta.agyConversationId,meta.terminalConfig.model,
      meta.terminalConfig.agyAccountId,window.homeTest.closed];
  }), [[['agy',sid,'lab/opaque:77@rev2'],['agy',sid,'gemini-4-helium-high']],sid,'original','lab/opaque:77@rev2','acct',[]]);
  assert.deepEqual(errors, []);
  record('Antigravity model picker keeps PTY, conversation, account and draft, and rejects unconfirmed changes');
} catch(error) {
  report.push({passed:false,error:String(error.stack||error)});
  if(page)await page.screenshot({path:path.join(output,'failure.png')}).catch(()=>{});
  throw error;
} finally {
  await writeFile(path.join(output,'report.json'),JSON.stringify(report,null,2)).catch(()=>{});
  await browser?.close();server?.kill();
  await Promise.all([`${fixture}.html`,`${fixture}.tsx`].map(file=>rm(file,{force:true})));
}
