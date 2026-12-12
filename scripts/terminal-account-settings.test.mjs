import assert from 'node:assert/strict';
import { access, rm, writeFile } from 'node:fs/promises';
import { spawn } from 'node:child_process';
import { chromium } from 'playwright-core';

// Real settings form with mocked account/model discovery and settings save.
const name = `terminal-account-settings-${process.pid}`;
let server, browser;
try {
  await writeFile(`${name}.html`, `<div id="root"></div><script type="module" src="/${name}.tsx"></script>`);
  await writeFile(`${name}.tsx`, `
import { render } from '@solidjs/web';
import { createSignal, flush, Show } from 'solid-js';
import { SettingsModal } from './src/components/SettingsModal';
import { api } from './src/ipc';
import { setState } from './src/store';
import './src/app.css';
const accounts = ['alice', 'bob'].map(id => ({ id, label:id, email:id+'@example.test', authMethod:'oauth-personal' }));
const snap = ids => ({ accounts:accounts.filter(a => ids.includes(a.id)).map(a => ({...a})), activeAccountId:'alice', credentialSupported:true });
const [open, setOpen] = createSignal(true);
const modelOptions = ids => ({ configOptions:[{ id:'model', options:ids.map(id => ({ value:id, name:'Model '+id })) }], modes:null });
let loadAccounts, loadModels;
let saved;
let switches = 0;
api.listAntigravityAccounts = () => new Promise(resolve => { loadAccounts = resolve; });
api.getModelOptions = () => new Promise(resolve => { loadModels = resolve; });
api.setSettings = async settings => { saved = structuredClone(settings.terminalMenuItems); };
api.switchAntigravityAccount = async () => { switches++; };
flush(() => setState(s => { s.settings = { simpleMode:true, terminalMenuItems:[
  { id:'first', name:'AGY 1', mode:'antigravity', agyAccountId:'alice', model:'pro', command:'', shell:'', args:[] },
  { id:'second', name:'AGY 2', mode:'antigravity', command:'', shell:'', args:[] },
] }; }));
window.fixture = {
  loaded: () => !!loadAccounts && !!loadModels,
  resolveAccounts: () => loadAccounts(snap(['alice', 'bob'])),
  resolveModels: () => loadModels(modelOptions(['flash', 'pro'])),
  refreshModels: ids => flush(() => setState(s => { s.modelOptions.antigravity = modelOptions(ids); })),
  refresh: ids => flush(() => setState(s => { s.antigravityAccounts = snap(ids); })),
  reopen: () => setOpen(true),
  saved: () => saved,
  switches: () => switches,
};
render(() => <Show when={open()}><SettingsModal onClose={() => setOpen(false)}/></Show>, document.getElementById('root')!);
`);
  const port = 18000 + process.pid % 1000;
  server = spawn(process.execPath, ['node_modules/vite/bin/vite.js', '--host', '127.0.0.1', '--port', String(port), '--strictPort'], {
    windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'], env: { ...process.env, NO_COLOR: '1' },
  });
  await new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error('Vite startup timed out')), 30000);
    server.stdout.on('data', data => { if (data.toString().includes('Local:')) { clearTimeout(timeout); resolve(); } });
    server.stderr.on('data', data => process.stderr.write(data));
    server.once('error', error => { clearTimeout(timeout); reject(error); });
    server.once('exit', code => { clearTimeout(timeout); reject(new Error('Vite exited: '+code)); });
  });
  let executablePath;
  for (const path of [process.env.TEST_BROWSER, '/usr/bin/google-chrome', '/usr/bin/chromium', 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe'].filter(Boolean)) {
    try { await access(path); executablePath = path; break; } catch { /* next candidate */ }
  }
  browser = await chromium.launch({ executablePath, headless:true, args:['--no-sandbox'] });
  const page = await browser.newPage({ viewport:{ width:1100, height:850 } });
  page.setDefaultTimeout(15000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.addInitScript(() => {
    let callback = 0;
    window.__TAURI_INTERNALS__ = {
      transformCallback: () => ++callback,
      metadata: { currentWindow:{ label:'main' }, currentWebview:{ label:'main' } },
      invoke: async command => {
        if (command === 'plugin:app|version') return '0.0.0';
        throw new Error(`Unexpected IPC: ${command}`);
      },
    };
  });
  await page.goto(`http://127.0.0.1:${port}/${name}.html`, { waitUntil:'domcontentloaded' });
  const fields = page.getByLabel('反重力 CLI 登录账号', { exact:true });
  const first = fields.first(), second = fields.nth(1);
  const models = page.getByLabel('反重力 CLI 启动模型', { exact:true });
  await page.waitForFunction(() => window.fixture?.loaded());
  assert.equal(await first.inputValue(), 'alice');
  assert.equal(await models.first().inputValue(), 'pro', 'show the saved model before discovery completes');
  await page.evaluate(() => window.fixture.resolveModels());
  await models.first().locator('option', { hasText:'Model pro' }).waitFor({ state:'attached' });
  assert.equal(await models.first().inputValue(), 'pro', 'retain selection when discovery replaces the fallback option');
  await models.first().selectOption('flash');
  await models.nth(1).selectOption('pro');
  await page.evaluate(() => window.fixture.refreshModels(['pro']));
  assert.equal(await models.first().inputValue(), 'flash', 'do not fall back to default when a model goes missing');
  await page.evaluate(() => window.fixture.refreshModels(['flash', 'pro']));
  assert.equal(await models.first().inputValue(), 'flash', 'retain selection after refresh');
  await models.nth(1).selectOption('');
  await page.evaluate(() => window.fixture.resolveAccounts());
  await first.locator('option', { hasText:'bob@example.test' }).waitFor({ state:'attached' });
  assert.equal(await first.inputValue(), 'alice', 'keep the saved choice when accounts finish loading');
  await first.selectOption('bob');
  await second.selectOption('alice');
  assert.equal(await first.inputValue(), 'bob');
  assert.equal(await second.inputValue(), 'alice');
  await page.evaluate(() => window.fixture.refresh(['alice']));
  assert.equal(await first.inputValue(), 'bob', 'missing account must not reset to current login');
  await page.evaluate(() => window.fixture.refresh(['alice', 'bob']));
  assert.equal(await first.inputValue(), 'bob', 'account refresh must not reset the selection');
  await second.selectOption('');
  await page.getByRole('button', { name:'+ Codex CLI', exact:true }).click();
  const codexModel = page.getByLabel('Codex CLI 启动模型', { exact:true });
  const codexPath = page.getByLabel(/Codex CLI 路径/);
  await codexPath.fill('/tools/codex');
  await codexModel.fill(' custom-model ');
  assert.equal(await fields.count(), 2, 'Codex must not offer an Antigravity account selector');
  await page.getByRole('button', { name:'保存', exact:true }).click();
  await page.waitForFunction(() => !!window.fixture.saved());
  const saved = await page.evaluate(() => window.fixture.saved());
  assert.equal(saved[0].agyAccountId, 'bob');
  assert.equal(saved[1].agyAccountId, undefined);
  assert.deepEqual(saved.map(item => item.model), ['flash', '', 'custom-model']);
  assert.equal(saved[2].mode, 'codex');
  assert.equal(saved[2].bypassPermissions, false);
  assert.equal(saved[2].agyAccountId, undefined);
  assert.equal(saved[2].command, '');
  await fields.first().waitFor({ state:'hidden' });
  await page.evaluate(() => window.fixture.reopen());
  assert.equal(await first.inputValue(), 'bob');
  assert.equal(await second.inputValue(), '');
  assert.equal(await models.first().inputValue(), 'flash', 'show the saved model when reopening with a cached list');
  assert.equal(await models.nth(1).inputValue(), '');
  assert.equal(await codexModel.inputValue(), 'custom-model');
  assert.equal(await codexPath.inputValue(), '/tools/codex');
  assert.equal(await page.evaluate(() => window.fixture.switches()), 0, 'editing terminal presets must not switch global accounts');
  assert.deepEqual(errors, []);
  console.log('Terminal settings: account and model selections survive refresh and save without switching the global login');
} finally {
  await browser?.close();
  server?.kill();
  await Promise.all([`${name}.html`, `${name}.tsx`].map(path => rm(path, { force:true })));
}
