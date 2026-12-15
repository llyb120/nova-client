// Windows smoke test. Both Nova/WebView2 and Chrome use disposable profiles.
// Use a debug build, with the frontend dev server running if the build needs it.
// TEST_BROWSER can specify the path of an installed Chrome/Chromium executable.
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { spawn, spawnSync } from 'node:child_process';
import { mkdir, mkdtemp, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { resolve, join } from 'node:path';
import { existsSync } from 'node:fs';

const root = process.cwd();
const executable = resolve(process.argv[2] || 'src-tauri/target/debug/nova.exe');
const profile = await mkdtemp(join(tmpdir(), 'nova-chrome-smoke-'));
const output = resolve('src-tauri/target/native-browser-smoke');
await mkdir(output, { recursive: true });
await writeFile(join(profile,'settings.json'),JSON.stringify({relayServer:'',relayToken:'',sessionShortcuts:[],lyraEnabled:false}));
const portServer = createServer(); await new Promise(r => portServer.listen(0, '127.0.0.1', r));
const debugPort = portServer.address().port; await new Promise(r => portServer.close(r));
const child = spawn(executable, [], { cwd: root, windowsHide: true, env: { ...process.env, NOVA_DATA_DIR: profile, WEBVIEW2_USER_DATA_FOLDER: join(profile,'app-runtime'), WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${debugPort} --remote-debugging-address=127.0.0.1 --disable-features=CalculateNativeWinOcclusion` }, stdio: ['ignore', 'ignore', 'pipe'] });
let stderr = '', spawnError;
child.stderr.on('data', d => { stderr += d; });
child.on('error', error => { spawnError = error; });
const sockets = [];
const sleep = ms => new Promise(r => setTimeout(r, ms));
let browser, fixture;
async function until(fn, label) {
  for (let i = 0; i < 150; i++) {
    if (spawnError) throw spawnError;
    if (child.exitCode !== null) throw Error(`Nova exited ${child.exitCode}: ${stderr.slice(-3000)}`);
    try { const value = await fn(); if (value) return value; } catch {}
    await sleep(100);
  }
  throw Error(`Timed out: ${label}`);
}
async function attach(target) {
  const socket = new WebSocket(target.webSocketDebuggerUrl); sockets.push(socket);
  await new Promise((r,j) => { socket.addEventListener('open',r,{once:true}); socket.addEventListener('error',j,{once:true}); });
  const pending = new Map(); let sequence = 0;
  socket.addEventListener('message', ({data}) => {
    const m = JSON.parse(data); const job = pending.get(m.id); if (!job) return;
    clearTimeout(job.timer); pending.delete(m.id); m.error ? job.reject(Error(JSON.stringify(m.error))) : job.resolve(m.result);
  });
  const call = (method, params = {}) => new Promise((resolve,reject) => { const id=++sequence; const timer=setTimeout(()=>{pending.delete(id);reject(Error(`${method} timed out`));},120000); pending.set(id,{resolve,reject,timer}); socket.send(JSON.stringify({id,method,params})); });
  const evaluate = async expression => { const v=await call('Runtime.evaluate',{expression,returnByValue:true,awaitPromise:true}); if(v.exceptionDetails)throw Error(JSON.stringify(v.exceptionDetails)); return v.result.value; };
  return { call, evaluate };
}
try {
  const mainTarget=await until(async()=> (await (await fetch(`http://127.0.0.1:${debugPort}/json/list`)).json()).find(t=>t.type==='page'&&!t.url.startsWith('devtools:')),'main');
  const main=await attach(mainTarget);
  await until(()=>main.evaluate('!!window.__TAURI_INTERNALS__&&!!document.querySelector(".app")'),'UI');
  const invoke=(command,args={})=>main.evaluate(`window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)},${JSON.stringify(args)})`);
  const thread = await invoke('create_thread', { cwd: profile, agentKind: 'lyra', model: '', mode: 'build', ephemeral: false });
  await invoke('report_activity', {threadId: thread.id});
  const connection = (operation, args = {}) => invoke('chrome_cdp_connection', {operation, args});
  const tool = (operation, args) => invoke('chrome_browser_ui', {operation, args});
  assert.equal((await connection('cdp_status')).cdpConnected, false);
  assert.equal((await tool('browser_tabs', {action: 'list'})).mode, 'headless');

  fixture = createServer((_, res) => {
    res.setHeader('Content-Type', 'text/html; charset=utf-8');
    res.end(`<!doctype html><title>Nova CDP fixture</title><input id="q"><button onclick="window.open('/popup')">New tab</button>`);
  });
  await new Promise(r => fixture.listen(0, '127.0.0.1', r));
  const url = `http://127.0.0.1:${fixture.address().port}/`;
  const chromeDir = join(profile, 'fixture-chrome');
  const executablePath = process.env.TEST_BROWSER || ['ProgramFiles', 'ProgramFiles(x86)', 'LOCALAPPDATA']
    .filter(key => !!process.env[key]).map(key => join(process.env[key], 'Google/Chrome/Application/chrome.exe')).find(path => existsSync(path));
  assert.ok(executablePath, 'Set TEST_BROWSER to the Chrome executable');
  browser = spawn(executablePath, [
    `--user-data-dir=${chromeDir}`, '--remote-debugging-address=127.0.0.1', '--remote-debugging-port=0',
    '--no-first-run', '--no-default-browser-check', '--disable-extensions', '--disable-background-networking', url,
  ], { stdio: 'ignore' });
  browser.on('error', err => { spawnError = err; });
  const endpoint = await until(async () => {
    const [port, path] = (await readFile(join(chromeDir,'DevToolsActivePort'), 'utf8')).split(/\r?\n/);
    return /^\d+$/.test(port) && path?.startsWith('/devtools/browser/') ? `ws://127.0.0.1:${port}${path}` : null;
  }, 'isolated Chrome endpoint');
  const connected = await connection('cdp_connect', {source:'manual', endpoint});
  assert.equal(connected.cdpConnected, true);
  assert.equal(JSON.stringify(connected).includes('/devtools/'), false);
  const tab = await until(async () => (await tool('browser_tabs', {action:'list', mode:'real'})).tabs
    .find(t => t.title === 'Nova CDP fixture'), 'Chrome fixture');
  assert.match(tab.tag, /^CD-/);
  const view = await tool('browser_view', {tab:tab.tag, screenshot:true});
  assert.ok(view.images?.[0]?.imageId);
  assert.equal(view.viewportScreenRect?.length, 5);
  const fill = await tool('browser_act', {tab:tab.tag, steps:[{op:'type', target:{selector:'#q'}, text:'Nova 输入'}]});
  assert.equal(fill.ok, true);
  const value = await tool('browser_eval', {tab:tab.tag, code:'document.querySelector("#q").value'});
  assert.equal(value.value, 'Nova 输入');
  const popup = await tool('browser_act', {tab:tab.tag, steps:[{op:'click', target:{selector:'button'}}]});
  assert.ok(popup.tab && popup.tab !== tab.tag);
  await tool('browser_tabs', {action:'close', tab:popup.tab});
  assert.equal((await connection('cdp_disconnect')).cdpConnected, false);
  await assert.rejects(tool('browser_view', {tab:tab.tag}));
  assert.equal(browser.exitCode, null, 'Disconnect must leave the user browser running');
  const fallback = await tool('browser_tabs', {action:'open', url, view:false});
  assert.match(fallback.tab, /^H/);
  await tool('browser_tabs', {action:'close', tab:fallback.tab});
  console.log('PASS WebView2, isolated Chrome CDP, screenshot, input, popup, disconnect, headless fallback');
} finally {
  for (const socket of sockets) socket.close();
  for (const proc of [browser, child]) {
    if (proc?.exitCode === null && proc.pid) spawnSync('taskkill',['/PID',String(proc.pid),'/T','/F'],{windowsHide:true,stdio:'ignore'});
  }
  if (fixture) await new Promise(r => fixture.close(r));
  await writeFile(join(output,'stderr.txt'),stderr);
}
