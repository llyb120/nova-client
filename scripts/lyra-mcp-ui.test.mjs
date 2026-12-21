import assert from "node:assert/strict";
import { access, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { spawn } from "node:child_process";
import { chromium } from "playwright-core";

// Exercise the real Solid MCP editor with in-memory IPC; never touch the user's config.
const settings = await readFile("src/components/SettingsModal.tsx", "utf8");
assert.match(settings.match(/const LYRA_TABS[^]*?\n\];/)[0], /id: "mcp", name: "MCP"/);
assert.match(settings, /<LyraConfigPanel\s+section=\{tab\(\) === "mcp"/);

const name = `lyra-mcp-check-${process.pid}`;
const screenshotDir = process.env.LYRA_MCP_SCREENSHOT_DIR || "";
let server, browser;
try {
  if (screenshotDir) await mkdir(screenshotDir, { recursive: true });
  await writeFile(`${name}.html`, `<div id="root"></div><script type="module" src="/${name}.tsx"></script>`);
  await writeFile(`${name}.tsx`, `
import { createSignal } from 'solid-js';
import { render } from '@solidjs/web';
import { api } from './src/ipc';
import { LyraConfigPanel } from './src/components/LyraConfigPanel';
import '@fontsource-variable/inter';
import './src/app.css';

let config = {
  model: 'main/test',
  extra: { keep: true },
  provider: { main: { api: 'openai-responses', options: { baseURL: 'https://example.test/v1' }, models: { test: {} } } },
  mcpServers: {
    filesystem: {
      command: 'npx',
      args: ['-y', '@modelcontextprotocol/server-filesystem', '/workspace/nova'],
      env: { LOG_LEVEL: 'info', ACCESS_TOKEN: '{env:FS_MCP_TOKEN}' },
      readOnlyTools: ['read_file'],
      extra: { keep: true },
    },
    docs: {
      url: 'https://docs.example.test/mcp',
      headers: { Authorization: 'Bearer {env:DOCS_TOKEN}' },
      enabled: true,
    },
    off: {
      url: 'http://10.0.0.1/mcp',
      disabled: true,
    },
  },
};

const saved = [];
const probeCalls = [];
const testCalls = [];
let nextSingleMode = 'ok';
let releasePendingTest = null;

api.getLyraConfig = async () => structuredClone(config);
api.getLyraPresets = async () => [];
api.saveLyraConfig = async next => { config = structuredClone(next); saved.push(config); };
api.refreshLyraConfig = async () => {};

api.probeLyraMcpServers = async servers => {
  probeCalls.push(structuredClone(servers));
  const map = servers ?? config.mcpServers ?? {};
  return Object.entries(map).map(([srvName, srv]) => {
    const enabled = srv?.enabled === undefined ? srv?.disabled !== true : srv.enabled !== false;
    if (!enabled) {
      return {
        name: srvName,
        status: 'disabled',
        latencyMs: 0,
        tools: [],
        hasMoreTools: false,
        checkedAt: Date.now(),
      };
    }
    if (srvName === 'docs') {
      return {
        name: srvName,
        status: 'error',
        errorCode: 'env_missing',
        latencyMs: 14,
        tools: [],
        hasMoreTools: false,
        error: '缺少环境变量 DOCS_TOKEN（已隐藏凭据），请设置后重试。',
        checkedAt: Date.now(),
      };
    }
    return {
      name: srvName,
      status: 'connected',
      latencyMs: 85,
      protocolVersion: '2025-06-18',
      serverInfo: { name: 'MockFS', version: '1.2.0' },
      tools: [
        { name: 'read_file', description: '读取工作区文本文件内容' },
        { name: 'list_directory', description: '列出目录中的文件与子目录' },
        { name: 'search_files', description: '按关键词搜索项目文件' },
        { name: 'write_file', description: '写入或覆盖文件内容' },
      ],
      hasMoreTools: false,
      checkedAt: Date.now(),
    };
  });
};

api.testLyraMcpServer = async (srvName, srv) => {
  testCalls.push({ name: srvName, server: structuredClone(srv) });
  if (nextSingleMode === 'deferred-error') {
    await new Promise(resolve => { releasePendingTest = resolve; });
    nextSingleMode = 'ok';
    return {
      name: srvName,
      status: 'error',
      errorCode: 'http_error',
      latencyMs: 120,
      tools: [],
      hasMoreTools: false,
      error: '远程服务返回 HTTP 401 Unauthorized（凭据已脱敏）',
      checkedAt: Date.now(),
    };
  }
  return {
    name: srvName,
    status: 'connected',
    latencyMs: 42,
    protocolVersion: '2025-06-18',
    serverInfo: { name: srvName + '-server', version: '2.0.1' },
    tools: [
      { name: 'read_file', description: '读取文件' },
      { name: 'list_directory', description: '列出目录' },
      { name: 'ping', description: '健康检查' },
    ],
    hasMoreTools: false,
    checkedAt: Date.now(),
  };
};

window.testSaved = () => saved;
window.testProbeCalls = () => probeCalls;
window.testSingleCalls = () => testCalls;
window.setNextSingleMode = mode => { nextSingleMode = mode; };
window.releasePendingTest = () => { const fn = releasePendingTest; releasePendingTest = null; fn?.(); };

const [section, setSection] = createSignal('providers');
render(() => <div class="modal-backdrop"><div class="modal settings-modal">
  <div class="modal-head">设置</div>
  <div class="modal-body">
    <div class="theme-seg" role="tablist" aria-label="Lyra 设置" style={{ 'margin-bottom': '16px' }}>
      <button type="button" class={{ 'theme-seg-btn': true, active: section() === 'providers' }} role="tab" onClick={() => setSection('providers')}>模型服务</button>
      <button type="button" class={{ 'theme-seg-btn': true, active: section() === 'mcp' }} role="tab" onClick={() => setSection('mcp')}>MCP</button>
    </div>
    <LyraConfigPanel section={section()} onSaver={save => { window.testSave = save; }} />
  </div>
  <div class="modal-foot"><button type="button" class="btn primary" onClick={() => void window.testSave()}>保存</button></div>
</div></div>, document.getElementById('root')!);
`);

  const port = 16000 + process.pid % 1000;
  server = spawn(process.execPath, ["node_modules/vite/bin/vite.js", "--host", "127.0.0.1", "--port", String(port), "--strictPort"], {
    windowsHide: true, stdio: ["ignore", "pipe", "pipe"], env: { ...process.env, NO_COLOR: "1" },
  });
  await new Promise((resolve, reject) => {
    let output = "";
    const timeout = setTimeout(() => reject(Error(`Vite startup timed out: ${output}`)), 30000);
    server.stdout.on("data", data => { output += data.toString(); if (output.includes("Local:")) { clearTimeout(timeout); resolve(); } });
    server.stderr.on("data", data => { output += data.toString(); });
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
    window.testConfirm = true;
    window.__TAURI_INTERNALS__ = { invoke: async command => {
      if (command === "plugin:dialog|message") return window.testConfirm ? "Ok" : "Cancel";
      throw Error("Unexpected IPC: " + command);
    } };
  });

  const baseUrl = `http://127.0.0.1:${port}`;
  const moduleResponse = await fetch(`${baseUrl}/src/components/LyraConfigPanel.tsx`, { signal: AbortSignal.timeout(30000) });
  assert.equal(moduleResponse.status, 200, `Vite could not transform the editor: ${await moduleResponse.text()}`);
  await page.goto(`${baseUrl}/${name}.html`, { waitUntil: "commit", timeout: 30000 });
  await page.locator(".lyra-providers-head").waitFor({ timeout: 30000 });

  // Switch to MCP tab -> triggers single automatic background probe.
  await page.getByRole("tab", { name: "MCP", exact: true }).click();
  const mcp = page.locator(".lyra-mcp");
  const rows = mcp.locator(".lyra-mcp-server");
  const row = srvName => rows.filter({ has: page.locator("strong.lyra-mcp-name", { hasText: new RegExp(`^${srvName}$`) }) });
  const save = () => page.evaluate(async () => { try { await window.testSave(); return ""; } catch (e) { return String(e); } });
  const saved = async () => page.evaluate(() => window.testSaved().at(-1));

  assert.equal(await rows.count(), 3);
  await page.waitForFunction(() => window.testProbeCalls().length === 1);

  // Verify live connection status pills, serverInfo, discovered tools, and overview strip.
  const fsCard = row("filesystem");
  const docsCard = row("docs");
  const offCard = row("off");

  assert.match(await mcp.locator(".lyra-mcp-overview-strip").innerText(), /共 3 个[\s\S]*1 已连接[\s\S]*1 连接失败[\s\S]*1 已停用/);
  assert.match(await fsCard.locator(".lyra-mcp-status").innerText(), /已连接 · 85ms/);
  assert.match(await fsCard.locator(".lyra-mcp-tool-count").innerText(), /4 个工具/);
  assert.match(await fsCard.locator(".lyra-mcp-probe-panel.connected").innerText(), /MockFS v1\.2\.0/);
  assert.match(await fsCard.locator(".lyra-mcp-probe-panel.connected").innerText(), /协议 2025-06-18/);
  assert.match(await docsCard.locator(".lyra-mcp-status").innerText(), /连接失败/);
  assert.match(await offCard.locator(".lyra-mcp-status").innerText(), /已停用/);
  assert.equal(await fsCard.getByRole("button", { name: "停用 MCP 服务器 filesystem" }).getAttribute("aria-pressed"), "true");
  assert.equal(await offCard.getByRole("button", { name: "启用 MCP 服务器 off" }).getAttribute("aria-pressed"), "false");

  // Capture crisp visual screenshots in dark & light themes showing connected tools + stdio form + error HTTP card + collapsed states.
  if (screenshotDir) {
    await page.setViewportSize({ width: 1120, height: 1220 });
    await page.evaluate(() => {
      document.documentElement.dataset.theme = "ink-dark";
      const body = document.querySelector(".modal-body");
      if (body) body.scrollTop = 0;
      return document.fonts.ready;
    });
    await page.screenshot({ path: `${screenshotDir}/lyra-mcp-dark.png`, fullPage: true, animations: "disabled" });

    // Light theme: collapse filesystem (compact connected pill + tool count) and expand docs (red error callout + HTTP form).
    await fsCard.locator(":scope > summary").click();
    await docsCard.locator(":scope > summary").click();
    await page.evaluate(() => {
      document.documentElement.dataset.theme = "ink-light";
      const body = document.querySelector(".modal-body");
      if (body) body.scrollTop = 0;
    });
    await page.screenshot({ path: `${screenshotDir}/lyra-mcp-light.png`, fullPage: true, animations: "disabled" });

    // Restore original expanded state & viewport for continued functional assertions.
    await docsCard.locator(":scope > summary").click();
    await fsCard.locator(":scope > summary").click();
    await page.setViewportSize({ width: 1120, height: 980 });
  }

  // Click discovered tool chip to toggle readOnlyTools directly without losing connected panel.
  const listDirChip = fsCard.locator(".lyra-mcp-probe-panel.connected .lyra-mcp-tool-chip", { hasText: "list_directory" });
  assert.equal(await listDirChip.getAttribute("aria-pressed"), "false");
  await listDirChip.click();
  assert.equal(await listDirChip.getAttribute("aria-pressed"), "true");
  assert.match(await fsCard.locator(".lyra-mcp-status").innerText(), /已连接 · 85ms/, "toggling readOnlyTools keeps live connection state");

  // Editing stdio form fields marks card stale ('配置已修改 · 点击测试') and syncs to JSON mode.
  await fsCard.getByRole("button", { name: "+ 添加参数", exact: true }).click();
  await fsCard.getByLabel("命令参数 4", { exact: true }).fill("--extra path with space");
  await fsCard.getByLabel("工作目录 (cwd)", { exact: true }).fill("/workspace/nova");
  assert.match(await fsCard.locator(".lyra-mcp-status").innerText(), /配置已修改 · 点击测试/);

  // Test single-server connecting -> error -> retry -> connected flow.
  await page.evaluate(() => window.setNextSingleMode("deferred-error"));
  await fsCard.getByRole("button", { name: "测试连接 MCP 服务器 filesystem" }).click();
  assert.match(await fsCard.locator(".lyra-mcp-status").innerText(), /连接中\.\.\./);
  await page.evaluate(() => window.releasePendingTest());
  await fsCard.locator(".lyra-mcp-probe-panel.error").waitFor();
  assert.match(await fsCard.locator(".lyra-mcp-probe-panel.error").innerText(), /HTTP 401/);
  await fsCard.getByRole("button", { name: "重试连接", exact: true }).click();
  await fsCard.locator(".lyra-mcp-probe-panel.connected").waitFor();
  assert.match(await fsCard.locator(".lyra-mcp-status").innerText(), /已连接 · 42ms/);

  // Test disabled server directly via header '测试连接' (works even while disabled!).
  await offCard.getByRole("button", { name: "测试连接 MCP 服务器 off" }).click();
  await page.waitForFunction(() => window.testSingleCalls().some(c => c.name === "off"));
  assert.match(await offCard.locator(".lyra-mcp-status").innerText(), /已连接 · 42ms/);

  // Form <-> JSON bi-directional sync & broken JSON guard.
  await fsCard.getByRole("button", { name: "JSON 模式", exact: true }).click();
  const fsJsonText = await fsCard.locator("textarea").inputValue();
  const fsJsonObj = JSON.parse(fsJsonText);
  assert.deepEqual(fsJsonObj.args, ["-y", "@modelcontextprotocol/server-filesystem", "/workspace/nova", "--extra path with space"]);
  assert.equal(fsJsonObj.cwd, "/workspace/nova");
  assert.deepEqual(fsJsonObj.readOnlyTools, ["read_file", "list_directory"]);
  assert.deepEqual(fsJsonObj.extra, { keep: true });

  // Typing broken JSON keeps JSON mode open and shows a friendly hint when attempting to switch to Form mode.
  await fsCard.locator("textarea").fill("{");
  await fsCard.getByRole("button", { name: "表单模式", exact: true }).click();
  assert.equal(await fsCard.locator("textarea").count(), 1, "broken JSON keeps JSON mode open");
  assert.match(await fsCard.locator(".lyra-mcp-mode-bar").innerText(), /无法解析/);
  assert.match(await save(), /有效.*JSON/);
  assert.equal(await page.evaluate(() => window.testSaved().length), 0);

  // Restore valid JSON and switch back to Form mode cleanly.
  await fsCard.locator("textarea").fill(fsJsonText);
  await fsCard.getByRole("button", { name: "表单模式", exact: true }).click();
  assert.equal(await fsCard.getByLabel("启动命令 (command)", { exact: true }).inputValue(), "npx");

  // Add new starter card (+ 添加 MCP 服务器), verify empty-name validation & rename behavior, then switch stdio -> HTTP cleanly.
  await mcp.getByRole("button", { name: "+ 添加 MCP 服务器", exact: true }).click();
  const addedCard = row("local-mcp");
  assert.equal(await addedCard.count(), 1);
  assert.equal(await addedCard.evaluate(el => el.open), true, "new starter card opens for editing");

  // Empty name: clicking '测试连接' reports local config_invalid and NEVER invokes test_lyra_mcp_server with "unnamed".
  const firstCard = rows.first();
  const singleCallsBeforeEmpty = await page.evaluate(() => window.testSingleCalls().length);
  await firstCard.getByLabel("服务器名称 1", { exact: true }).fill("");
  await firstCard.getByRole("button", { name: "测试连接 MCP 服务器 未命名服务器" }).click();
  await firstCard.locator(".lyra-mcp-probe-panel.error").waitFor();
  assert.match(await firstCard.locator(".lyra-mcp-probe-panel.error").innerText(), /配置无效/);
  assert.match(await firstCard.locator(".lyra-mcp-probe-panel.error").innerText(), /名称不能为空/);
  assert.equal(await page.evaluate(() => window.testSingleCalls().length), singleCallsBeforeEmpty, "empty-name card must not call IPC with fabricated unnamed");
  assert.equal(await page.evaluate(() => window.testSingleCalls().some(c => c.name === "unnamed")), false);

  // Fixing empty name immediately clears stuck config_invalid error; renaming a connected card preserves connected status cleanly.
  await firstCard.getByLabel("服务器名称 1", { exact: true }).fill("local-mcp");
  assert.equal(await addedCard.locator(".lyra-mcp-probe-panel.error").count(), 0, "fixing empty name clears config_invalid");
  assert.match(await addedCard.locator(".lyra-mcp-status").innerText(), /未检测/);
  await addedCard.getByRole("button", { name: "测试连接 MCP 服务器 local-mcp" }).click();
  await addedCard.locator(".lyra-mcp-probe-panel.connected").waitFor();
  await addedCard.getByLabel("服务器名称 1", { exact: true }).fill("local-mcp-renamed");
  const renamedAdded = row("local-mcp-renamed");
  assert.match(await renamedAdded.locator(".lyra-mcp-status").innerText(), /已连接 · 42ms/, "valid rename keeps connected status via uid");
  assert.match(await docsCard.locator(".lyra-mcp-status").innerText(), /连接失败/, "rename does not leak status onto other cards");
  await renamedAdded.getByLabel("服务器名称 1", { exact: true }).fill("docs");
  assert.equal(await rows.first().locator(".lyra-mcp-probe-panel.connected").count(), 0, "duplicate rename clears stale connected badge");
  await rows.first().getByLabel("服务器名称 1", { exact: true }).fill("local-mcp");

  await addedCard.getByRole("button", { name: "远程服务 (HTTP)", exact: true }).click();
  await addedCard.getByLabel("服务地址 (URL)", { exact: true }).fill("https://api.example.test/mcp");
  await addedCard.locator(".lyra-mcp-form").getByRole("button", { name: "添加", exact: true }).first().click();
  await addedCard.getByLabel("请求头 (headers)名称", { exact: true }).fill("X-Api-Key");
  await addedCard.getByLabel("请求头 (headers)值", { exact: true }).fill("{env:REMOTE_KEY}");
  const useProxyCheckbox = addedCard.getByLabel("经过代理 (useProxy)", { exact: true });
  assert.equal(await useProxyCheckbox.isChecked(), false, "useProxy defaults to false");
  await useProxyCheckbox.check();
  await addedCard.getByRole("button", { name: "JSON 模式", exact: true }).click();
  const addedJson = JSON.parse(await addedCard.locator("textarea").inputValue());
  assert.equal(addedJson.url, "https://api.example.test/mcp");
  assert.deepEqual(addedJson.headers, { "X-Api-Key": "{env:REMOTE_KEY}" });
  assert.equal(addedJson.useProxy, true);
  assert.equal(Object.hasOwn(addedJson, "command"), false, "switching to HTTP strips stdio fields");
  assert.equal(Object.hasOwn(addedJson, "args"), false);

  // Multi-server JSON import with duplicate rename preview.
  await mcp.getByRole("button", { name: "导入 JSON", exact: true }).click();
  const importPayload = JSON.stringify({
    mcpServers: {
      filesystem: { command: "node", args: ["alt.mjs"] },
      github: { command: "npx", args: ["-y", "@modelcontextprotocol/server-github"] },
    },
  }, null, 2);
  await mcp.getByLabel("导入 MCP JSON 输入框", { exact: true }).fill(importPayload);
  assert.match(await mcp.locator(".lyra-mcp-import-preview").innerText(), /filesystem → filesystem-2/);
  assert.match(await mcp.locator(".lyra-mcp-import-preview").innerText(), /github \(stdio\)/);
  await mcp.getByRole("button", { name: "确认导入", exact: true }).click();
  assert.equal(await row("filesystem-2").count(), 1);
  assert.equal(await row("github").count(), 1);

  // Manual '检测全部' re-probes all servers.
  await mcp.getByRole("button", { name: "检测全部", exact: true }).click();
  await page.waitForFunction(() => window.testProbeCalls().length === 2);

  // Enable 'off' and verify Provider draft + MCP save together cleanly.
  await offCard.getByRole("button", { name: "启用 MCP 服务器 off" }).click();
  await page.getByRole("tab", { name: "模型服务", exact: true }).click();
  await page.locator(".lyra-provider").first().getByLabel("显示名称").first().fill("模型草稿");
  await page.getByRole("tab", { name: "MCP", exact: true }).click();
  assert.equal(await save(), "");
  const savedConfig = await saved();
  assert.equal(savedConfig.provider.main.name, "模型草稿");
  assert.deepEqual(savedConfig.extra, { keep: true });
  assert.deepEqual(savedConfig.mcpServers.filesystem.readOnlyTools, ["read_file", "list_directory"]);
  assert.deepEqual(savedConfig.mcpServers.filesystem.extra, { keep: true });
  assert.equal(savedConfig.mcpServers.off.enabled, true);
  assert.equal(savedConfig.mcpServers.off.disabled, false);
  assert.equal(savedConfig.mcpServers["local-mcp"].url, "https://api.example.test/mcp");
  assert.equal(savedConfig.mcpServers["local-mcp"].useProxy, true);
  assert.equal(savedConfig.mcpServers.github.command, "npx");
  assert.equal(savedConfig.mcpServers["filesystem-2"].command, "node");

  // Reloading from file while already on MCP tab re-triggers automatic background probe.
  const probeCallsBeforeReload = await page.evaluate(() => window.testProbeCalls().length);
  await page.locator("details.lyra-file-settings > summary").click();
  await page.locator("details.lyra-file-settings").getByRole("button", { name: "从文件重新加载", exact: true }).click();
  await page.waitForFunction(expected => window.testProbeCalls().length === expected, probeCallsBeforeReload + 1);

  // Delete cancel vs confirm, then delete all to verify empty state + one-click starter creation.
  await page.evaluate(() => { window.testConfirm = false; });
  const countBeforeDelete = await rows.count();
  await row("github").getByRole("button", { name: "删除 MCP 服务器 github" }).click();
  assert.equal(await rows.count(), countBeforeDelete);

  await page.evaluate(() => { window.testConfirm = true; });
  while (await rows.count() > 0) {
    const prev = await rows.count();
    await rows.first().locator("summary button.lyra-del").click();
    await page.waitForFunction(expected => document.querySelectorAll(".lyra-mcp-server").length === expected, prev - 1);
  }
  await mcp.locator(".lyra-mcp-empty").waitFor();
  assert.equal(await mcp.getByRole("button", { name: "添加本地命令 (stdio)", exact: true }).count(), 1);
  assert.equal(await mcp.getByRole("button", { name: "添加远程服务 (HTTP)", exact: true }).count(), 1);
  assert.equal(await mcp.getByRole("button", { name: "导入 mcpServers JSON", exact: true }).count(), 1);

  await mcp.getByRole("button", { name: "添加远程服务 (HTTP)", exact: true }).click();
  assert.equal(await row("remote-mcp").count(), 1);
  await row("remote-mcp").getByRole("button", { name: "测试连接 MCP 服务器 remote-mcp" }).click();
  await row("remote-mcp").locator(".lyra-mcp-probe-panel.connected").waitFor();

  // Verify ZERO horizontal overflow at 420x900 across all 3 themes (ink-dark, ink-light, rainbow).
  await page.setViewportSize({ width: 420, height: 900 });
  await mcp.getByRole("button", { name: "导入 JSON", exact: true }).click();
  await page.evaluate(() => {
    document.querySelectorAll(".lyra-mcp details").forEach(el => { el.open = true; });
  });
  for (const theme of ["ink-dark", "ink-light", "rainbow"]) {
    await page.evaluate(value => { document.documentElement.dataset.theme = value; }, theme);
    const overflow = await page.evaluate(() =>
      [...document.querySelectorAll(".modal-body, .lyra-mcp, .lyra-mcp-server, .lyra-mcp-import-box, .lyra-mcp-probe-panel")]
        .filter(el => el.clientWidth && el.scrollWidth > el.clientWidth + 1)
        .map(el => ({ class: el.className, client: el.clientWidth, scroll: el.scrollWidth })),
    );
    assert.deepEqual(overflow, [], `MCP UI fits 420px narrow viewport in ${theme}`);
  }

  assert.deepEqual(errors, []);
  console.log("Lyra MCP friendly form, live status/tools, JSON sync, import, empty state, 3 themes & 420px layout passed");
} finally {
  await browser?.close();
  server?.kill();
  await Promise.all([`${name}.html`, `${name}.tsx`].map(path => rm(path, { force: true })));
}
