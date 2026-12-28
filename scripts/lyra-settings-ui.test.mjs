import assert from "node:assert/strict";
import { access, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { spawn } from "node:child_process";
import { test } from "node:test";

test("Lyra offers only native and CTF scheduling and defaults old settings to native", async () => {
  const [modal, panel] = await Promise.all([
    readFile(new URL("../src/components/SettingsModal.tsx", import.meta.url), "utf8"),
    readFile(new URL("../src/components/WorkspacePanel.tsx", import.meta.url), "utf8"),
  ]);
  const signal = modal.match(/const \[lyraScheduler, setLyraScheduler\] = createSignal<[^>]+>\(([^)]*)\);/);
  assert.ok(signal);
  const init = new Function("s", "return (" + signal[1].trim().replace(/,$/, "") + ");");
  for (const settings of [undefined, {}, { flowSchedulerEnabled: true }, { lyraScheduler: "flow" },
    { lyraScheduler: "default" }, { lyraScheduler: "unknown" }]) {
    assert.equal(init(settings), "default");
  }
  assert.equal(init({ lyraScheduler: "ctf", flowSchedulerEnabled: true }), "ctf");
  const select = modal.match(/<select\s[^>]*value=\{lyraScheduler\(\)\}[\s\S]*?<\/select>/)?.[0];
  assert.ok(select);
  assert.deepEqual([...select.matchAll(/<option value="([^"]+)"/g)].map(m => m[1]), ["default", "ctf"]);
  assert.match(modal, /lyraScheduler:\s*lyraScheduler\(\),/);
  assert.doesNotMatch(modal + panel, /flowSchedulerEnabled|WorkspaceFlow|inspect_flow/);
  assert.doesNotMatch(modal, /ponytail/i);
});

test("LyraConfigPanel Solid form hierarchy, model fetch and narrow layout", async (t) => {
  let chromium;
  try {
    await access("node_modules/vite/bin/vite.js");
    ({ chromium } = await import("playwright-core"));
  } catch {
    t.skip("vite / playwright-core not installed in node_modules");
    return;
  }
  // Exercise the real Solid form with an in-memory config at the IPC boundary.
  const name = `lyra-settings-check-${process.pid}`;
  const screenshots = "tmp/lyra-settings";
  let server, browser;
  try {
    await mkdir(screenshots, { recursive: true });
    await writeFile(`${name}.html`, `<div id="root"></div><script type="module" src="/${name}.tsx"></script>`);
    await writeFile(`${name}.tsx`, `
  import { render } from '@solidjs/web';
  import { api } from './src/ipc';
  import { LyraConfigPanel } from './src/components/LyraConfigPanel';
  import '@fontsource-variable/inter';
  import './src/app.css';
  let config = {
    $schema: 'keep-this-schema', model: 'primary/gpt-5',
    provider: {
      primary: {
        name: '日常模型', preset: 'commandcode',
        options: { apiKey: 'sk-example', headers: { 'X-Project': 'nova' }, temperature: 0.7 },
        models: {
          'gpt-5': { name: 'GPT-5', fieldSources:{context:'manual',output:'manual'}, providerContextCap:200000, providerOutputCap:32000, limit: { context: 800000, output: 384000 }, variants: { high: { reasoningEffort: 'high' } } },
          'claude-sonnet': { name: 'Claude Sonnet' },
        },
      },
      'local-codex': { name: '本地 Codex', preset: 'local-codex', models: { codex: {} } },
    },
  };
  const calls = { saved: [], fetched: [], refresh: 0, reads: 0 };
  let holdNextRead=false;
  const deferredReads=[];
  window.fixtureHoldRead=()=>{holdNextRead=true};
  window.fixtureHeldCount=()=>deferredReads.length;
  window.fixtureReleaseRead=()=>{const resolve=deferredReads.shift();resolve?.()};
  window.fixtureSetCap=(out,ctx)=>{config.provider.primary.models["gpt-5"].providerOutputCap=out;config.provider.primary.models["gpt-5"].providerContextCap=ctx};
  api.lyraLoginStatus = async () => ({ ok: true });
  api.getLyraConfig = async () => {calls.reads++;const value=structuredClone(config);if(holdNextRead){holdNextRead=false;return new Promise(resolve=>deferredReads.push(()=>resolve(value)))}return value};
  api.getLyraCatalogs = async () => JSON.parse(localStorage.getItem("fixture-model-cache") || "{}");
  api.getLyraPresets = async () => [
    { id: 'commandcode', name: 'Command Code', baseURL: 'https://api.commandcode.ai/provider/v1' },
    { id: 'local-codex', name: '本地 Codex', baseURL: '', local: true },
    { id: 'codebuddy', name: 'CodeBuddy（本地 API）', baseURL: '', local: true },
    { id: 'openai-compatible', name: 'OpenAI 兼容', baseURL: '' },
  ];
  api.saveLyraConfig = async next => {
    const old=config;config=structuredClone(next);
    // Match backend ownership of the legacy cap, not an unsaved draft.
    for(const field of ["providerOutputCap","providerContextCap"]){
      delete config.provider.primary.models["gpt-5"][field];
      if(old.provider.primary.options.apiKey===config.provider.primary.options.apiKey && old.provider.primary.models["gpt-5"][field]!=null)
        config.provider.primary.models["gpt-5"][field]=old.provider.primary.models["gpt-5"][field];
    }
    calls.saved.push(structuredClone(config));
  };
  api.refreshLyraConfig = async () => { calls.refresh++; };
  api.fetchLyraModels = async (id, provider) => {
    calls.fetched.push({ id, provider });
    const result = Object.fromEntries(Array.from({ length: 18 }, (_, i) => ['fetched-' + i, { name: '自动获取模型' + i + '-' + 'long-model-name-'.repeat(5) }]));
    result['bound-model'] = { name:'Updated exact model', limit:{context:900000,output:384000}, providerOutputCap:32000 };
    result['gpt-5'] = {name:'GPT-5 fresh',limit:{context:900000,output:384000},providerContextCap:300000,providerOutputCap:48000};
    result['kimi-k3.2-flash'] = {name:'Kimi K3.2 Flash endpoint only',providerContextCap:1048000,providerOutputCap:32000};
    result['known-model'] = {name:'Kimi directory fixture',limit:{context:1048576,output:1048576},providerContextCap:1048000,providerOutputCap:32000};
    if (provider.options.apiKey === 'sk-example') localStorage.setItem('fixture-model-cache', JSON.stringify({[id]:result}));
    return result;
  };
  window.testCalls = () => calls;
  render(() => <div class="modal-backdrop"><div class="modal settings-modal">
    <div class="modal-head">设置</div>
    <div class="settings-tabs"><button class="settings-tab active">Lyra</button></div>
    <div class="modal-body"><LyraConfigPanel section="providers" onSaver={save => { window.testSave = save; }} /></div>
    <div class="modal-foot"><button class="btn primary" onClick={() => window.testSave()}>保存</button></div>
  </div></div>, document.getElementById('root')!);
  `);
    const port = 15000 + process.pid % 1000;
    server = spawn(process.execPath, ["node_modules/vite/bin/vite.js", "--host", "127.0.0.1", "--port", String(port), "--strictPort"], {
      windowsHide: true, stdio: ["ignore", "pipe", "pipe"], env: { ...process.env, NO_COLOR: "1" },
    });
    await new Promise((resolve, reject) => {
      const timeout = setTimeout(() => reject(Error("Vite startup timed out")), 20000);
      server.stdout.on("data", data => { if (data.toString().includes("Local:")) { clearTimeout(timeout); resolve(); } });
      server.on("error", error => { clearTimeout(timeout); reject(error); });
      server.on("exit", code => { clearTimeout(timeout); reject(Error("Vite exited: " + code)); });
    });
    let executablePath;
    for (const path of [process.env.TEST_BROWSER, "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe", "C:/Program Files/Google/Chrome/Application/chrome.exe"].filter(Boolean)) {
      try { await access(path); executablePath = path; break; } catch {}
    }
    assert.ok(executablePath, "Set TEST_BROWSER to a Chromium executable");
    browser = await chromium.launch({ executablePath, headless: true });
    const page = await browser.newPage({ viewport: { width: 1120, height: 980 } });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    await page.addInitScript(() => {
      window.__TAURI_INTERNALS__ = { invoke: async command => {
        if (command === 'plugin:dialog|message') return 'Ok';
        throw Error('Unexpected IPC: ' + command);
      } };
    });
    await page.goto(`http://127.0.0.1:${port}/${name}.html`, { waitUntil: "domcontentloaded", timeout: 30000 });
    const providers = page.locator("details.lyra-provider");
    const primary = providers.first();
    await primary.waitFor();
    assert.equal(await providers.count(), 2);
    assert.equal(await primary.evaluate(el => el.open), true, "first provider is immediately usable");
    assert.equal(await providers.nth(1).evaluate(el => el.open), false, "other providers stay compact");
    assert.equal(await primary.locator("details.lyra-model").first().evaluate(el => el.open), false);
    const coldModel=primary.locator("details.lyra-model").first();
    const shown=async()=> (await coldModel.innerText()).replace(/,/g,"");
    const output=coldModel.getByLabel("最大输出",{exact:true});
    const context=coldModel.getByLabel("上下文窗口",{exact:true});
    await coldModel.locator(":scope > summary").click();
    assert.match(await shown(),/生效：32000 tokens（端点上限（已保存）/);
    assert.match(await shown(),/生效：200k tokens（端点上限（已保存）/);
    assert.equal(await output.inputValue(),"384000");
    assert.equal(await context.inputValue(),"800000");
    await output.fill("16000");
    assert.match(await shown(),/生效：16000 tokens（手动设置）.*端点上限（已保存） 32000/);
    await output.fill("");
    assert.match(await shown(),/生效：32000 tokens（目录无匹配值，端点上限（已保存））/);
    await output.fill("384000");
    await context.fill("");
    assert.match(await shown(),/生效：200k tokens（目录无匹配值，端点上限（已保存））/);
    await context.fill("800000");
    // A displayed cap is not inherited by a model whose name happens to look similar.
    const modelId=coldModel.getByPlaceholder("如 gpt-5");
    await modelId.fill("GPT-5");
    assert.doesNotMatch(await shown(),/端点上限（已保存）/);
    assert.match(await shown(),/生效：384000 tokens（手动设置）/);
    await modelId.fill("gpt-5");
    assert.match(await shown(),/生效：32000 tokens（端点上限（已保存）/);
    const providerKey=primary.getByLabel("API Key",{exact:true});
    await providerKey.fill("sk-edited");
    assert.doesNotMatch(await shown(),/端点上限（已保存）/);
    await providerKey.fill("sk-example");
    assert.match(await shown(),/生效：32000 tokens（端点上限（已保存）/);
    const base=primary.getByLabel("Base URL",{exact:true});
    await base.fill("https://other.example/v1");
    assert.doesNotMatch(await shown(),/端点上限（已保存）/);
    await base.fill("");
    assert.match(await shown(),/生效：200k tokens（端点上限（已保存）/);
    await coldModel.locator(":scope > summary").click();
    const advanced = primary.locator("details.lyra-advanced").filter({ has: page.getByLabel("ID", { exact: true }) });
    assert.equal(await advanced.evaluate(el => el.open), false, "advanced fields start collapsed");
    await page.evaluate(() => document.fonts.ready);
    for (const theme of ["ink-dark", "ink-light"]) {
      await page.evaluate(value => { document.documentElement.dataset.theme = value; }, theme);
      await page.screenshot({ path: `${screenshots}/${theme}.png`, fullPage: true, animations: "disabled" });
    }
    await page.evaluate(() => { document.documentElement.dataset.theme = "ink-dark"; });
    await primary.locator("section.lyra-models").evaluate(el => el.scrollIntoView({ block: "start" }));
    await page.screenshot({ path: `${screenshots}/ink-dark-models.png`, fullPage: true, animations: "disabled" });

    // Fetch and close without saving: a real remounted Solid panel reads the refreshed catalog.
    await primary.getByRole("button", { name:"获取模型", exact:true }).click();
    await page.waitForFunction(() => !!localStorage.getItem("fixture-model-cache"));
    assert.equal(await page.evaluate(() => window.testCalls().saved.length), 0);
    await page.reload({waitUntil:"domcontentloaded"});
    await coldModel.locator(":scope > summary").click();
    assert.match(await shown(),/生效：48000 tokens（端点上限；手动设置：384000/);
    assert.match(await shown(),/生效：300k tokens（端点上限；手动设置：800k/);
    assert.equal(await output.inputValue(),"384000");
    assert.equal(await context.inputValue(),"800000");
    await coldModel.locator(":scope > summary").click();
    await primary.locator(".lyra-model-catalog summary").click();
    assert.match(await primary.locator(".lyra-model-catalog").innerText(), /Updated exact model/);
    // The actual settings DOM represents unknown catalog and known endpoint
    // distinctly; an endpoint-only Kimi no longer displays the default 200k.
    const endpointRow = primary.locator(".lyra-model-names > span").filter({hasText:"Kimi K3.2 Flash endpoint only"});
    const endpointText = (await endpointRow.innerText()).replace(/,/g,"");
    assert.match(endpointText,/models.dev：上下文 未知 · 输出 未知/);
    assert.match(endpointText,/生效上下文 1048k tokens（目录无匹配值，端点上限）/);
    assert.match(endpointText,/生效输出 32000 tokens（目录无匹配值，端点上限）/);
    const knownText = (await primary.locator(".lyra-model-names > span").filter({hasText:"Kimi directory fixture"}).innerText()).replace(/,/g,"");
    assert.match(knownText,/models.dev：上下文 1048576 · 输出 1048576/);
    assert.match(knownText,/生效上下文 1048k tokens（端点上限；目录：1048576/);
    assert.match(knownText,/生效输出 32000 tokens（端点上限；目录：1048576/);
    assert.match((await primary.locator(".lyra-model-catalog").innerText()).replace(/,/g,""), /384000[\s\S]*32000/);
    assert.equal(await page.evaluate(() => window.testCalls().saved.length), 0);
    await primary.getByLabel("API Key", { exact: true }).fill("sk-edited");
    await advanced.locator(":scope > summary").press("Enter");
    const rules = advanced.getByRole("region", { name: "模型上下文规则", exact: true });
    await rules.getByRole("button", { name: "添加规则", exact: true }).click();
    await rules.getByLabel("上下文规则 1 关键词", { exact: true }).fill("gpt");
    await rules.getByLabel("上下文规则 1 窗口", { exact: true }).fill("100k");
    await advanced.locator(":scope > summary").click();
    await primary.locator(":scope > summary").click();
    await primary.locator(":scope > summary").press("Enter");
    assert.equal(await primary.getByLabel("API Key", { exact: true }).inputValue(), "sk-edited");
    await advanced.locator(":scope > summary").click();
    assert.equal(await rules.getByLabel("上下文规则 1 窗口", { exact: true }).inputValue(), "100k");
    await advanced.locator(":scope > summary").click();
    const firstModel = primary.locator("details.lyra-model").first();
    await firstModel.locator(":scope > summary").click();
    await firstModel.getByLabel("上下文窗口", { exact: true }).fill("256000");
    assert.match(await firstModel.textContent(), /256k tokens（手动设置）/);
    await firstModel.locator(":scope > summary").click();
    await advanced.locator(":scope > summary").click();
    await rules.getByRole("button", { name: "添加规则", exact: true }).click();
    await rules.getByLabel("上下文规则 2 关键词", { exact: true }).fill("sonnet");
    await rules.getByLabel("上下文规则 2 窗口", { exact: true }).fill("100K");
    const secondModel = primary.locator("details.lyra-model").nth(1);
    await secondModel.locator(":scope > summary").click();
    assert.match(await secondModel.textContent(), /100k tokens（规则：sonnet）/);
    await rules.getByRole("button", { name: "上移上下文规则 2", exact: true }).click();
    assert.equal(await rules.getByLabel("上下文规则 1 关键词", { exact: true }).inputValue(), "sonnet");
    await rules.getByRole("button", { name: "下移上下文规则 1", exact: true }).click();
    assert.equal(await rules.getByLabel("上下文规则 1 关键词", { exact: true }).inputValue(), "gpt");
    await rules.getByRole("button", { name: "添加规则", exact: true }).click();
    await rules.getByRole("button", { name: "删除上下文规则 3", exact: true }).click();
    assert.equal(await rules.getByRole("textbox").count(), 4);
    await rules.screenshot({ path: `${screenshots}/context-rules.png`, animations: "disabled" });
    await primary.getByRole("button", { name: "获取模型", exact: true }).click();
    assert.equal(await page.locator(".lyra-default-model").count(), 0, "default model card is removed");
    assert.equal(await page.evaluate(() => window.testCalls().fetched[0].provider.options.apiKey), "sk-edited");

    await primary.getByRole("button", { name: "添加模型", exact: true }).click();
    const addedModel = primary.locator("details.lyra-model").last();
    assert.equal(await addedModel.evaluate(el => el.open), true, "new model opens for editing");
    await addedModel.getByLabel("模型 ID", { exact: true }).fill("temporary-model");
    await addedModel.getByRole("button", { name: "删除", exact: true }).click();
    assert.equal(await primary.locator("details.lyra-model").count(), 2);
    for (const presetId of ["local-codex", "codebuddy"]) {
      await page.getByLabel("添加 Provider", { exact: true }).selectOption(presetId);
      const addedProvider = providers.first();
      assert.equal(await addedProvider.evaluate(el => el.open), true, "new provider opens for editing");
      assert.equal(await addedProvider.getByLabel("API Key", { exact: true }).count(), 0, "local credentials need no key");
      await addedProvider.getByRole("combobox").first().selectOption("");
      assert.equal(await addedProvider.locator("details.lyra-advanced").filter({ has: page.getByLabel("ID", { exact: true }) }).evaluate(el => el.open), true, "switching to manual exposes required protocol settings");
      await addedProvider.locator(":scope > summary").getByRole("button", { name: "删除", exact: true }).click();
    }
    await page.waitForFunction(() => document.querySelectorAll("details.lyra-provider").length === 2);
    await page.getByLabel("添加 Provider", { exact: true }).selectOption("manual");
    const manual = providers.first();
    const manualAdvanced = manual.locator("details.lyra-advanced").filter({ has: page.getByLabel("ID", { exact: true }) });
    assert.equal(await manualAdvanced.evaluate(el => el.open), true, "new manual provider exposes its required ID");
    await manualAdvanced.getByLabel("ID", { exact: true }).fill("manual-test");
    assert.equal(await manualAdvanced.evaluate(el => el.open), true, "editing required ID does not collapse advanced fields");
    await manual.locator(":scope > summary").getByRole("button", { name: "删除", exact: true }).click();
    await page.waitForFunction(() => document.querySelectorAll("details.lyra-provider").length === 2);

    await page.getByRole("button", { name: "保存", exact: true }).click();
    await page.waitForFunction(() => window.testCalls().saved.length === 1);
    const saved = await page.evaluate(() => window.testCalls().saved[0]);
    assert.equal(saved.$schema, "keep-this-schema");
    assert.equal(saved.model, "primary/gpt-5", "provider edits preserve the configured default model");
    assert.deepEqual(saved.provider.primary.options, { apiKey: "sk-edited", headers: { "X-Project": "nova" }, temperature: 0.7 });
    assert.deepEqual(saved.provider.primary.contextRules, [{ keyword: "gpt", context: 100000 }, { keyword: "sonnet", context: 100000 }]);
    assert.equal(saved.provider.primary.models["gpt-5"].limit.context, 256000);
    assert.deepEqual(saved.provider.primary.models["gpt-5"].variants, { high: { reasoningEffort: "high" } });
    assert.deepEqual(Object.keys(saved.provider), ["primary", "local-codex"]);
    await page.evaluate(() => window.testSave());
    assert.equal(await page.evaluate(() => window.testCalls().saved.length), 1, "unchanged forms do not save again");

    // Race reproducer: old request held, latest reload applies first.
    await page.evaluate(()=>localStorage.removeItem("fixture-model-cache"));
    await page.locator(".lyra-file-settings > summary").click();
    const reloadButton=page.getByRole("button",{name:"从文件重新加载"});
    const waitCap=async(out,ctx)=>page.waitForFunction(({out,ctx})=>{
      const text=document.querySelector("details.lyra-model")?.textContent.replace(/,/g,"")||"";
      return text.includes("生效："+out+" tokens（端点上限（已保存）")&&text.includes("生效："+ctx+"k tokens（端点上限（已保存）");
    },{out,ctx});
    const hold=async(out,ctx,n)=>{
      await page.evaluate(({out,ctx})=>{window.fixtureSetCap(out,ctx);window.fixtureHoldRead()},{out,ctx});
      await reloadButton.click();
      await page.waitForFunction(n=>window.fixtureHeldCount()===n,n);
    };
    await hold(24000,140000,1);
    await page.evaluate(()=>window.fixtureSetCap(16000,120000));
    await reloadButton.click();await waitCap(16000,120);
    await page.evaluate(()=>window.fixtureReleaseRead());await page.waitForTimeout(150);
    await waitCap(16000,120);
    // Reverse order: an old response must not apply even temporarily while
    // the newest requested reload is still waiting.
    await hold(23000,130000,1);
    await hold(15000,110000,2);
    await page.evaluate(()=>window.fixtureReleaseRead());await page.waitForTimeout(150);
    await waitCap(16000,120);
    await page.evaluate(()=>window.fixtureReleaseRead());await waitCap(15000,110);
    // Edit during a pending reload; never overwrite new user input.
    await hold(21000,130000,1);
    await primary.getByLabel("API Key",{exact:true}).fill("edited-while-reading");
    await page.evaluate(()=>window.fixtureReleaseRead());await page.waitForTimeout(150);
    assert.equal(await primary.getByLabel("API Key",{exact:true}).inputValue(),"edited-while-reading");
    assert.doesNotMatch((await coldModel.textContent()).replace(/,/g,""),/端点上限（已保存）/);
    await primary.getByLabel("API Key",{exact:true}).fill("sk-edited");
    // A real write must not be blocked by an older optional save-read.
    // Its reread is held while a later reload becomes authoritative.
    await page.evaluate(()=>{window.fixtureSetCap(22000,130000);window.fixtureHoldRead();window.pendingSave=window.testSave()});
    await page.waitForFunction(()=>window.fixtureHeldCount()===1);
    await page.evaluate(()=>window.fixtureSetCap(14000,100000));
    await reloadButton.click();await waitCap(14000,100);
    await page.evaluate(async()=>{window.fixtureReleaseRead();await window.pendingSave});
    await waitCap(14000,100);

    await page.setViewportSize({ width: 420, height: 900 });
    await page.evaluate(() => {
      document.documentElement.dataset.theme = "ink-light";
      document.querySelectorAll('.lyra-config details').forEach(el => { el.open = true; });
      document.querySelector('.modal-body').scrollTop = 0;
    });
    const overflow = await page.evaluate(() => [...document.querySelectorAll('.modal-body, .lyra-config, .lyra-config details, .lyra-config section')]
      .filter(el => el.clientWidth && el.scrollWidth > el.clientWidth + 1)
      .map(el => ({ class: el.className, client: el.clientWidth, scroll: el.scrollWidth })));
    assert.deepEqual(overflow, [], "expanded form does not overflow on narrow windows");
    await page.screenshot({ path: `${screenshots}/narrow-expanded.png`, fullPage: true, animations: "disabled" });
    await rules.screenshot({ path: `${screenshots}/narrow-context-rules.png`, animations: "disabled" });
    const previousRefreshes=await page.evaluate(()=>window.testCalls().refresh);
    await page.locator("details.lyra-file-settings").getByRole("button", { name: "从文件重新加载", exact: true }).click();
    await page.waitForFunction(previous=>window.testCalls().refresh === previous+1,previousRefreshes);
    assert.deepEqual(errors, []);
    console.log("Lyra settings: hierarchy, keyboard collapse, edit persistence, model fetch, automatic/pasted login, add/delete, serialization and narrow layout passed");
    console.log(`Screenshots: ${screenshots}`);
  } finally {
    await browser?.close();
    server?.kill();
    await Promise.all([`${name}.html`, `${name}.tsx`].map(path => rm(path, { force: true })));
  }
});

test("Advanced Lyra interleaving stays off on old desktops, saves, and reopens on a narrow viewport", async (t) => {
  let chromium;
  try {
    await access("node_modules/vite/bin/vite.js");
    ({ chromium } = await import("playwright-core"));
  } catch {
    t.skip("vite / playwright-core not installed");
    return;
  }
  let executablePath;
  for (const path of [process.env.TEST_BROWSER, "/usr/bin/chromium", "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe", "C:/Program Files/Google/Chrome/Application/chrome.exe"].filter(Boolean)) {
    try { await access(path); executablePath = path; break; } catch {}
  }
  if (!executablePath) {
    t.skip("Set TEST_BROWSER to a Chromium executable");
    return;
  }
  const name = `lyra-interleaved-settings-${process.pid}`;
  let server, browser;
  try {
    await writeFile(`${name}.html`, `<meta name="viewport" content="width=device-width"><div id="root"></div><script type="module" src="/${name}.tsx"></script>`);
    await writeFile(`${name}.tsx`, `
      import { render } from "@solidjs/web";
      import { createSignal, Show } from "solid-js";
      import { api } from "./src/ipc";
      import { setState } from "./src/store";
      import { SettingsModal } from "./src/components/SettingsModal";
      import { PermissionCard } from "./src/components/PermissionCard";
      import { InterleavedBadge } from "./src/components/InterleavedBadge";
      import "./src/app.css";
      // Use the actual form and save path; stub the settings backend at IPC.
      const saved = () => JSON.parse(localStorage.getItem("fixture-config") ?? JSON.stringify({
        sceneModels: { lightweight: [{agentKind:"lyra",model:"test/light"}],
          coding: [{agentKind:"lyra",model:"test/code"}],
          computer: [{agentKind:"lyra",model:"test/compute"}] },
        lyraScheduler: "ctf", effortGovernorEnabled: true,
      }));
      api.setSettings = async next => { localStorage.setItem("fixture-config", JSON.stringify(next)); };
      api.getAutomationMcpStatus = async () => null;
      setState(s => { s.settings = saved(); });
      const actions = [
        {optionId:"once", name:"允许一次", kind:"allow_once"},
        {optionId:"session", name:"本会话信任", kind:"allow_always"},
        {optionId:"reject", name:"拒绝", kind:"reject_once"},
      ];
      api.respondPermission = async (requestKey, optionId) => {
        localStorage.setItem("fixture-permission", JSON.stringify({requestKey, optionId}));
      };
      const requested = {
        threadId:"fixture-thread", requestKey:"marker", options:actions,
        toolCall:{kind:"other", rawInput:{
          interleavedOneShot:true, tool:"write",
          arguments:{path:"sample.txt", content:"x".repeat(400)+"<img src=x>END"+String.fromCodePoint(0x202e)},
        }},
      };
      const ordinary = {
        threadId:"fixture-thread", requestKey:"ordinary", options:actions,
        toolCall:{kind:"other", title:"现有工具", rawInput:{path:"sample.txt"}},
      };
      render(() => {
        const [open, setOpen] = createSignal(false);
        return <>
          <button onClick={() => setOpen(true)}>打开设置</button>
          <PermissionCard req={requested} /><PermissionCard req={ordinary} />
          <span class="composer-run-stats"><InterleavedBadge running={false} cacheRate="82.4%"
            stats={{predictions:3,hits:2,native:4,frames:0,background:1,resumes:1,overlapMs:1540,discardedTokensEstimate:21}} /></span>
          <Show when={open()}><SettingsModal onClose={() => setOpen(false)} /></Show>
        </>;
      }, document.getElementById("root")!);
    `);
    const port = 18500 + process.pid % 1000;
    server = spawn(process.execPath, ["node_modules/vite/bin/vite.js", "--host", "127.0.0.1", "--port", String(port), "--strictPort"], {stdio: ["ignore", "pipe", "pipe"]});
    await new Promise((resolve, reject) => {
      const timeout = setTimeout(() => reject(Error("Vite startup timed out")), 20000);
      const ready = data => {
        if (!String(data).includes(`127.0.0.1:${port}`)) return;
        clearTimeout(timeout); resolve();
      };
      server.stdout.on("data", ready);
      server.stderr.on("data", ready);
      server.on("exit", code => { clearTimeout(timeout); reject(Error(`Vite exited (${code})`)); });
    });
    browser = await chromium.launch({ executablePath, headless: true, args: ["--no-sandbox"] });
    const page = await browser.newPage({ viewport: { width: 1120, height: 760 } });
    page.setDefaultTimeout(15000);
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    const openAdvanced = async () => {
      await page.getByRole("button", {name: "打开设置"}).click();
      await page.getByRole("button", {name: "高级选项", exact: true}).click();
    };
    const toggle = page.getByRole("checkbox", {name: "交错推理（实验）", exact: true});
    const open = page.getByRole("button", {name: "打开设置"});
    const config = () => page.evaluate(() => JSON.parse(localStorage.getItem("fixture-config")));
    await page.goto(`http://127.0.0.1:${port}/${name}.html`, {waitUntil: "domcontentloaded"});
    const inspectStats = async () => {
      const badge = page.getByRole("button", {name:"查看交错推理统计"});
      assert.match(await badge.innerText(), /1[.]5 s/);
      await badge.click();
      const panel=page.getByRole("dialog", {name:"交错推理统计"});
      assert.deepEqual(await panel.locator("dd").allTextContents(), ["2 / 3", "4 次", "0 次", "1 次", "1 次", "约 1.5 s", "约 21 tokens", "82.4%"]);
      assert.ok(await panel.evaluate(el=>el.getBoundingClientRect().right<=innerWidth && el.scrollWidth<=el.clientWidth+1));
      await panel.getByRole("button",{name:"关闭统计"}).click();
    };
    await inspectStats();
    const marker = page.locator(".perm-card").filter({hasText:"交错推理工具（仅本次）"});
    const ordinary = page.locator(".perm-card").filter({hasText:"现有工具"});
    const rendered = await marker.locator("pre").textContent();
    assert.ok(rendered.includes("<img src=x>END"));
    assert.ok(rendered.includes('\\u202e'));
    assert.equal(await marker.locator("img").count(), 0);
    assert.deepEqual(await marker.getByRole("button").allTextContents(), ["允许一次", "拒绝"]);
    assert.deepEqual(await ordinary.getByRole("button").allTextContents(), ["允许一次", "本会话信任", "拒绝"]);
    await marker.getByRole("button", {name:"允许一次"}).click();
    assert.deepEqual(await page.evaluate(() => JSON.parse(localStorage.getItem("fixture-permission"))), {
      requestKey:"marker", optionId:"once",
    });
    await openAdvanced();
    assert.equal(await toggle.isChecked(), false);
    await toggle.check();
    await page.getByRole("button", {name: "取消", exact: true}).click();
    await openAdvanced();
    assert.equal(await toggle.isChecked(), false, "cancel did not change the setting");
    await toggle.check();
    await page.getByRole("button", {name: "保存", exact: true}).click();
    await toggle.waitFor({state:"detached"});
    assert.equal((await config()).interleavedToolsEnabled, true);
    assert.equal((await config()).lyraScheduler, "ctf");
    assert.equal((await config()).effortGovernorEnabled, true);
    await page.setViewportSize({width:390,height:844});
    await page.reload({waitUntil:"domcontentloaded"});
    await open.waitFor();
    await inspectStats();
    await openAdvanced();
    assert.equal(await toggle.isChecked(), true);
    const width = await page.locator(".settings-modal").evaluate(el => el.getBoundingClientRect().right);
    assert.ok(width <= 391, "modal remains within a 390px viewport");
    await toggle.uncheck();
    await page.getByRole("button", {name: "保存", exact: true}).click();
    await toggle.waitFor({state:"detached"});
    assert.equal((await config()).interleavedToolsEnabled, false);
    assert.deepEqual(errors, []);
  } finally {
    await browser?.close();
    server?.kill();
    await Promise.all([rm(`${name}.html`, {force:true}), rm(`${name}.tsx`, {force:true})]);
  }
});
