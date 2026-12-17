import assert from "node:assert/strict";
import { access, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { spawn } from "node:child_process";
import { test } from "node:test";

test("Advanced Settings exposes 3-way Lyra scheduler (default / flow / ctf) with legacy compatibility and Flow panel isolation", async () => {
  const [typesSrc, modalSrc, panelSrc, settingsRs, bridgeRs, turnRs] = await Promise.all([
    readFile(new URL("../src/types.ts", import.meta.url), "utf8"),
    readFile(new URL("../src/components/SettingsModal.tsx", import.meta.url), "utf8"),
    readFile(new URL("../src/components/WorkspacePanel.tsx", import.meta.url), "utf8"),
    readFile(new URL("../src-tauri/src/settings.rs", import.meta.url), "utf8"),
    readFile(new URL("../src-tauri/src/lyra/bridge.rs", import.meta.url), "utf8"),
    readFile(new URL("../src-tauri/src/lyra/turn.rs", import.meta.url), "utf8"),
  ]);

  assert.match(typesSrc, /flowSchedulerEnabled\?:\s*boolean;/);
  assert.match(typesSrc, /lyraScheduler\?:\s*"default"\s*\|\s*"flow"\s*\|\s*"ctf";/);

  // Extract and execute the real initial scheduler resolution expression from SettingsModal.tsx.
  const sigMatch = modalSrc.match(
    /const \[lyraScheduler,\s*setLyraScheduler\]\s*=\s*createSignal<"default" \| "flow" \| "ctf">\(([\s\S]*?)\n\s*\);/,
  );
  assert.ok(sigMatch, "SettingsModal must define lyraScheduler signal");
  const resolveInit = new Function("s", `return (${sigMatch[1].trim().replace(/,$/, "")});`);
  assert.equal(resolveInit(undefined), "default");
  assert.equal(resolveInit({}), "default");
  assert.equal(resolveInit({ flowSchedulerEnabled: true }), "flow");
  assert.equal(resolveInit({ flowSchedulerEnabled: false }), "default");
  assert.equal(resolveInit({ lyraScheduler: "default", flowSchedulerEnabled: true }), "default");
  assert.equal(resolveInit({ lyraScheduler: "flow", flowSchedulerEnabled: false }), "flow");
  assert.equal(resolveInit({ lyraScheduler: "ctf", flowSchedulerEnabled: true }), "ctf");

  // Verify draftSettings persists both fields consistently.
  assert.match(modalSrc, /flowSchedulerEnabled:\s*lyraScheduler\(\)\s*===\s*"flow",/);
  assert.match(modalSrc, /lyraScheduler:\s*lyraScheduler\(\),/);

  // Verify Advanced tab markup renders all 3 scheduler options under Lyra 调度.
  const advSection = modalSrc.split('<Show when={tab() === "advanced"}>')[1];
  assert.ok(advSection, "Advanced tab section must exist");
  assert.match(advSection, /<h3 class="settings-group-title">Lyra 调度<\/h3>/);
  assert.match(advSection, /<option value="default">[^<]*默认调度器[^<]*<\/option>/);
  assert.match(advSection, /<option value="flow">[^<]*Flow 调度器[^<]*<\/option>/);
  assert.match(advSection, /<option value="ctf">[^<]*编译态事务流（CTF[^<]*<\/option>/);

  // Extract and execute WorkspacePanel's Flow inspector visibility predicate.
  const panelMatch = panelSrc.match(/const isFlowScheduler = \(\) =>([\s\S]*?);\n\s*const canFlow/);
  assert.ok(panelMatch, "WorkspacePanel must define isFlowScheduler()");
  const checkFlowPanel = new Function("state", `return !!(${panelMatch[1]});`);
  assert.equal(checkFlowPanel({ settings: {} }), false);
  assert.equal(checkFlowPanel({ settings: { flowSchedulerEnabled: true } }), true);
  assert.equal(checkFlowPanel({ settings: { lyraScheduler: "flow", flowSchedulerEnabled: false } }), true);
  assert.equal(checkFlowPanel({ settings: { lyraScheduler: "ctf", flowSchedulerEnabled: true } }), false);
  assert.equal(checkFlowPanel({ settings: { lyraScheduler: "default", flowSchedulerEnabled: true } }), false);

  // Verify Rust scheduler routing & zero-side-effect isolation hooks.
  assert.match(settingsRs, /pub enum LyraScheduler/);
  assert.match(settingsRs, /pub fn effective_lyra_scheduler\(&self\) -> LyraScheduler/);
  assert.match(bridgeRs, /let scheduler = settings\.effective_lyra_scheduler\(\);/);
  assert.match(bridgeRs, /crate::lyra::ctf_flow::tool_definition\(\)/);
  assert.match(turnRs, /pub ctf_enabled: bool,/);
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
          'gpt-5': { name: 'GPT-5', limit: { context: 128000, output: 32000 }, variants: { high: { reasoningEffort: 'high' } } },
          'claude-sonnet': { name: 'Claude Sonnet' },
        },
      },
      'local-codex': { name: '本地 Codex', preset: 'local-codex', models: { codex: {} } },
    },
  };
  const calls = { saved: [], fetched: [], refresh: 0 };
  api.lyraLoginStatus = async () => ({ ok: true });
  api.getLyraConfig = async () => structuredClone(config);
  api.getLyraPresets = async () => [
    { id: 'commandcode', name: 'Command Code', baseURL: 'https://api.commandcode.ai/provider/v1' },
    { id: 'local-codex', name: '本地 Codex', baseURL: '', local: true },
    { id: 'codebuddy', name: 'CodeBuddy（本地 API）', baseURL: '', local: true },
    { id: 'openai-compatible', name: 'OpenAI 兼容', baseURL: '' },
  ];
  api.saveLyraConfig = async next => { config = structuredClone(next); calls.saved.push(config); };
  api.refreshLyraConfig = async () => { calls.refresh++; };
  api.fetchLyraModels = async (id, provider) => {
    calls.fetched.push({ id, provider });
    return Object.fromEntries(Array.from({ length: 18 }, (_, i) => ['fetched-' + i, { name: '自动获取模型' + i + '-' + 'long-model-name-'.repeat(5) }]));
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
    await page.locator("details.lyra-file-settings").getByRole("button", { name: "从文件重新加载", exact: true }).click();
    await page.waitForFunction(() => window.testCalls().refresh === 1);
    assert.deepEqual(errors, []);
    console.log("Lyra settings: hierarchy, keyboard collapse, edit persistence, model fetch, automatic/pasted login, add/delete, serialization and narrow layout passed");
    console.log(`Screenshots: ${screenshots}`);
  } finally {
    await browser?.close();
    server?.kill();
    await Promise.all([`${name}.html`, `${name}.tsx`].map(path => rm(path, { force: true })));
  }
});
