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
const codexAccounts = ['work', 'personal'].map(id => ({ id, label:id, email:id+'@codex.test', authMethod:'chatgpt', planType:'Plus', profileDir:id, addedAt:1, lastUsedAt:1 }));
const snap = ids => ({ accounts:accounts.filter(a => ids.includes(a.id)).map(a => ({...a})), activeAccountId:'alice', credentialSupported:true });
const codexSnap = ids => ({ accounts:codexAccounts.filter(a => ids.includes(a.id)).map(a => ({...a})), activeAccountId:'work', canInteractiveLogin:true });
const [open, setOpen] = createSignal(true);
const cliIds = ['flash', 'pro', 'native/sku:Default', 'native/sku:default', ...Array.from({length:19}, (_,i)=>'opaque/model-'+i)];
const modelOptions = ids => ({ configOptions:[{ id:'model', options:ids.map(id => ({ value:id, name:id.startsWith('native/')?'Same display name':'Model '+id })) }], modes:null });
const cliCatalog = () => modelOptions([...cliIds, 'flash', '', '   ']);
let loadAccounts, loadModels, loadCodexAccounts, loadCodexModels, refreshModels;
let saved;
let switches = 0;
let codexSwitches = 0;
api.listAntigravityAccounts = () => new Promise(resolve => { loadAccounts = resolve; });
api.getModelOptions = (kind, refresh) => {
  if(kind !== 'antigravity') throw Error('Unexpected catalog '+kind);
  return new Promise(resolve => { if(refresh) refreshModels = resolve; else loadModels = resolve; });
};
api.listCodexAccounts = () => new Promise(resolve => { loadCodexAccounts = resolve; });
api.getCodexTerminalModels = () => new Promise(resolve => { loadCodexModels = resolve; });
api.setSettings = async settings => { saved = structuredClone(settings.terminalMenuItems); };
api.switchAntigravityAccount = async () => { switches++; };
api.switchCodexAccount = async () => { codexSwitches++; };
flush(() => setState(s => { s.settings = { simpleMode:true, terminalMenuItems:[
  { id:'first', name:'AGY 1', mode:'antigravity', agyAccountId:'alice', model:'pro', command:'', shell:'', args:[] },
  { id:'second', name:'AGY 2', mode:'antigravity', command:'', shell:'', args:[] },
  { id:'third', name:'Codex 1', mode:'codex', codexAccountId:'work', model:'gpt-5.4', command:'', shell:'', args:[] },
] }; }));
window.fixture = {
  loaded: () => !!loadAccounts && !!loadModels && !!loadCodexAccounts && !!loadCodexModels,
  resolveAccounts: () => loadAccounts(snap(['alice', 'bob'])),
  resolveModels: () => loadModels(cliCatalog()),
  resolveCodexAccounts: () => loadCodexAccounts(codexSnap(['work', 'personal'])),
  resolveCodexModels: () => loadCodexModels(modelOptions(['gpt-5.4', 'gpt-5.3-codex'])),
  refreshPending: () => !!refreshModels,
  refreshModels: ids => { const resolve = refreshModels; refreshModels = undefined; resolve(ids ? modelOptions(ids) : cliCatalog()); },
  refresh: ids => flush(() => setState(s => { s.antigravityAccounts = snap(ids); })),
  refreshCodex: ids => flush(() => setState(s => { s.codexAccounts = codexSnap(ids); })),
  reopen: () => setOpen(true),
  saved: () => saved,
  switches: () => switches,
  codexSwitches: () => codexSwitches,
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
  const codexAccountField = page.getByLabel('Codex CLI 登录账号', { exact:true }).first();
  const codexModelField = page.getByLabel('Codex CLI 启动模型', { exact:true }).first();
  await page.waitForFunction(() => window.fixture?.loaded());
  assert.equal(await first.inputValue(), 'alice');
  assert.equal(await models.first().inputValue(), 'pro', 'show the saved model before discovery completes');
  assert.equal(await codexAccountField.inputValue(), 'work');
  assert.equal(await codexModelField.inputValue(), 'gpt-5.4');
  await page.evaluate(() => window.fixture.resolveModels());
  await page.evaluate(() => window.fixture.resolveCodexModels());
  await models.first().locator('option', { hasText:'Model pro' }).waitFor({ state:'attached' });
  await codexModelField.locator('option', { hasText:'Model gpt-5.4' }).waitFor({ state:'attached' });
  assert.equal(await models.first().inputValue(), 'pro', 'retain selection when discovery replaces the fallback option');
  assert.equal(await codexModelField.inputValue(), 'gpt-5.4', 'retain Codex model selection when discovery completes');
  assert.equal(await models.first().locator('option').count(), 24, '23 unique models plus the default, excluding duplicate and empty IDs');
  assert.equal(await models.nth(1).locator('option').count(), 24);
  assert.equal(await page.getByText('（23 个可用模型）', {exact:true}).count(), 2);
  assert.deepEqual(await models.first().locator('option').evaluateAll(options => options.map(o=>o.value)), ['', 'flash', 'pro', 'native/sku:Default', 'native/sku:default', ...Array.from({length:19}, (_,i)=>'opaque/model-'+i)]);
  assert.deepEqual(await models.first().locator('option', {hasText:'Same display name'}).allTextContents(), ['Same display name · native/sku:Default', 'Same display name · native/sku:default'], 'same-name CLI models can be distinguished by their IDs');
  await models.first().selectOption('native/sku:default');
  await models.nth(1).selectOption('pro');
  await codexModelField.selectOption('gpt-5.3-codex');
  const refresh = page.getByRole('button', {name:'刷新模型', exact:true}).first();
  await refresh.click();
  await page.waitForFunction(() => window.fixture.refreshPending());
  await page.evaluate(() => window.fixture.refreshModels(['pro']));
  await page.waitForFunction(() => document.querySelector('[aria-label="反重力 CLI 启动模型"]').options.length === 3);
  assert.equal(await models.first().inputValue(), 'native/sku:default', 'do not fall back to default when a model goes missing');
  await refresh.click();
  await page.waitForFunction(() => window.fixture.refreshPending());
  await page.evaluate(() => window.fixture.refreshModels());
  await page.waitForFunction(() => document.querySelector('[aria-label="反重力 CLI 启动模型"]').options.length === 24);
  assert.equal(await models.first().inputValue(), 'native/sku:default', 'retain selection after refresh');
  await models.nth(1).selectOption('');
  await page.evaluate(() => window.fixture.resolveAccounts());
  await page.evaluate(() => window.fixture.resolveCodexAccounts());
  await first.locator('option', { hasText:'bob@example.test' }).waitFor({ state:'attached' });
  await codexAccountField.locator('option', { hasText:'personal@codex.test' }).waitFor({ state:'attached' });
  assert.equal(await first.inputValue(), 'alice', 'keep the saved choice when accounts finish loading');
  assert.equal(await codexAccountField.inputValue(), 'work', 'keep the saved Codex choice when accounts finish loading');
  await first.selectOption('bob');
  await second.selectOption('alice');
  await codexAccountField.selectOption('personal');
  assert.equal(await first.inputValue(), 'bob');
  assert.equal(await second.inputValue(), 'alice');
  assert.equal(await codexAccountField.inputValue(), 'personal');
  await page.evaluate(() => window.fixture.refresh(['alice']));
  assert.equal(await first.inputValue(), 'bob', 'missing account must not reset to current login');
  await page.evaluate(() => window.fixture.refresh(['alice', 'bob']));
  assert.equal(await first.inputValue(), 'bob', 'account refresh must not reset the selection');
  await page.evaluate(() => window.fixture.refreshCodex(['work']));
  assert.equal(await codexAccountField.inputValue(), 'personal', 'missing Codex account must not reset to current login');
  await page.evaluate(() => window.fixture.refreshCodex(['work', 'personal']));
  assert.equal(await codexAccountField.inputValue(), 'personal', 'Codex account refresh must not reset the selection');
  await second.selectOption('');
  await page.getByRole('button', { name:'保存', exact:true }).click();
  await page.waitForFunction(() => !!window.fixture.saved());
  const saved = await page.evaluate(() => window.fixture.saved());
  assert.equal(saved[0].agyAccountId, 'bob');
  assert.equal(saved[1].agyAccountId, undefined);
  assert.equal(saved[2].codexAccountId, 'personal');
  assert.deepEqual(saved.map(item => item.model), ['native/sku:default', '', 'gpt-5.3-codex']);
  await fields.first().waitFor({ state:'hidden' });
  await page.evaluate(() => window.fixture.reopen());
  assert.equal(await first.inputValue(), 'bob');
  assert.equal(await second.inputValue(), '');
  assert.equal(await codexAccountField.inputValue(), 'personal');
  assert.equal(await models.first().inputValue(), 'native/sku:default', 'show the saved model when reopening with a cached list');
  assert.equal(await models.nth(1).inputValue(), '');
  assert.equal(await page.evaluate(() => window.fixture.switches()), 0, 'editing terminal presets must not switch global accounts');
  assert.equal(await page.evaluate(() => window.fixture.codexSwitches()), 0, 'editing Codex presets must not switch global Codex accounts');
  assert.deepEqual(errors, []);
  console.log('Terminal settings: Antigravity & Codex account and model selections survive refresh and save without switching global logins');
} finally {
  await browser?.close();
  server?.kill();
  await Promise.all([`${name}.html`, `${name}.tsx`].map(path => rm(path, { force:true })));
}
