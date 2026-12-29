import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";

const server = await createServer({ logLevel: "error", server: { host: "127.0.0.1", port: 5206, strictPort: false } });
const store = testHostStore();
let browser;
try {
  await server.listen();
  browser = await chromium.launch({ executablePath: process.env.TEST_BROWSER || process.env.CHROMIUM_PATH ||
    (existsSync("/usr/bin/chromium") ? "/usr/bin/chromium" : undefined) });
  const page = await browser.newPage({ viewport: { width: 1500, height: 840 } });
  page.setDefaultTimeout(12000);
  await page.route("**/*", r => new URL(r.request().url()).hostname === "127.0.0.1" ? r.continue() : r.abort());
  await page.exposeFunction("nativeBotStore", store.run);
  await page.addInitScript(nativeFixture);
  await page.addInitScript(() => {
    const api = window.__TAURI_INTERNALS__, base = api.invoke;
    const brains = new Map();
    const callbacks = new Map(), turnListeners = [], register = api.transformCallback;
    api.transformCallback = (fn, once) => {
      const id = register(fn, once);
      callbacks.set(id, fn);
      return id;
    };
    window.finishManualTurn = threadId => {
      sessionStorage.setItem("review-ready", "1");
      for (const id of turnListeners) callbacks.get(id)?.({ payload: { threadId, running: false } });
    };
    window.reviews = [];
    api.invoke = async (cmd, a = {}) => {
      if (cmd === "plugin:event|listen" && a.event === "acp:turn") turnListeners.push(a.handler);
      if (cmd === "list_projects") return [{ path: "/code/atlas" }, { path: "/code/harbor" }];
      if (cmd === "bot_work_status" && a.reviewRequest && a.reviewRequest === sessionStorage.getItem("review-task")) {
        window.reviews.push(a.reviewRequest);
        if (!sessionStorage.getItem("review-ready")) return { cwd: "/code/atlas", terminal: false, prompts: [] };
        return { cwd: "/code/atlas", terminal: false, prompts: [{ text: "项目选错了，应该是 Harbor", at: 12345 }] };
      }
      if (cmd === "personal_bot_summarize" && a.input === "交付版本卡片预览") {
        window.calls.push({ cmd, ...a });
        return "交付版本";
      }
      if (cmd === "create_thread" && a.botBrain) {
        const t = await base(cmd, a);
        brains.set(t.id, t);
        return structuredClone(t);
      }
      if (cmd === "get_thread" && brains.has(a.threadId)) return structuredClone(brains.get(a.threadId));
      if (cmd === "send_prompt" && brains.has(a.threadId)) {
        const t = brains.get(a.threadId);
        const push = row => t.items.push({ id: t.items.length + 1, ...row });
        push({ type: "user", text: a.text });
        push({ type: "tool", kind: "bot_dispatch", status: "completed",
          rawInput: { action: "start", title: "交付版本导出", cwd: "/code/atlas" } });
        push({ type: "turn", stopReason: "bot_handoff" });
        return;
      }
      return base(cmd, a);
    };
  });
  page.on("pageerror", e => console.error(e.message));
  await page.goto(server.resolvedUrls.local[0], { waitUntil: "domcontentloaded" });
  await page.waitForFunction(async () => !!(await import("/src/store.ts")).state.settings);
  const { id, key, notice } = await page.evaluate(async () => {
    const rt = await import("/src/bots/runtime.ts");
    const id = await rt.prepareBotCreate(), key = crypto.randomUUID(), notice = crypto.randomUUID();
    sessionStorage.setItem("review-task", key);
    await rt.createBot("事项助手", id);
    const { lines, ...body } = structuredClone(rt.bots().find(b => b.id === id));
    const expected = body.revision++, now = Date.now(), title = "交付版本卡片预览";
    const text = title + " · 已中断\n未找到运行中的轮次或完成记录。请核对工作会话，未自动重发。";
    const dispatchedText = "给交付版本卡片加上预览";
    body.tasks.push({ id: key, request: key, title, phase: "interrupted", target: { agentKind: "lyra", model: "test/light" },
      project: "/code/atlas", after: 0, started: now - 300000, linked: true, dispatchedText, matter: { id: key, title },
      completedAt: now - 20000, updates: [{ at: now - 20000, stage: "interrupted", text }] });
    body.stoppedNotices = [{ id: key, matterId: key, title, phase: "interrupted", at: now - 20000 }];
    await window.nativeBotStore({ kind: "commit", id, expected, body, changes: [], wake: false, append: [
      { id: key, role: "user", text: dispatchedText, topicTask: key },
      { id: notice, role: "assistant", task: key, text, workUpdate: "interrupted" },
    ] });
    rt.select(id);
    return { id, key, notice };
  });
  const receipt = page.locator('[data-line-id="' + notice + '"] .bot-assistant:visible');
  const row = page.locator('[data-matter-id="' + key + '"]:visible');
  await receipt.waitFor();
  await page.locator(".bot-panel:visible .bot-matters-trigger").click();
  await row.waitFor();
  for (const el of [receipt, row]) {
    assert.equal(await el.getAttribute("data-work-status"), "error");
    assert.notEqual(await el.evaluate(e => getComputedStyle(e).boxShadow), "none");
    assert.equal((await el.innerText()).match(/结果待核对/g)?.length, 1);
    assert.doesNotMatch(await el.innerText(), /已中断/);
  }
  await page.waitForFunction(() => window.reviews.length === 1);
  await page.evaluate(key => window.finishManualTurn(key), key);
  await receipt.locator(".bot-notice-badge", { hasText: "项目已纠正" }).waitFor();
  assert.match(await receipt.innerText(), /已记住.*harbor.*尚未确认/);
  assert.doesNotMatch(await row.innerText(), /已完成|已中断/);
  assert.equal(await row.getAttribute("data-work-status"), "corrected");
  const stored = (await store.run({ kind: "read", id })).bot;
  assert.equal(stored.lines.length, 2);
  assert.equal(stored.stoppedNotices.length, 0);
  assert.equal(stored.memory[0].scope, "交付版本");
  assert.equal(stored.memory[0].value, "/code/harbor");
  assert.doesNotMatch(JSON.stringify(stored), /项目选错了|未找到运行/);
  const calls = await page.evaluate(() => window.calls);
  assert.deepEqual(calls.filter(c => c.botLink || c.cmd === "cancel_turn"), []);
  assert.deepEqual(calls.filter(c => c.cmd === "personal_bot_summarize").map(c => c.input), ["交付版本卡片预览"]);
  await page.reload({ waitUntil: "domcontentloaded" });
  await receipt.locator(".bot-notice-badge", { hasText: "项目已纠正" }).waitFor();
  await page.waitForFunction(() => window.reviews.length === 1);
  assert.equal(await page.evaluate(() => window.calls.some(c => c.cmd === "personal_bot_summarize")), false);
  const work = await page.evaluate(async id => {
    const rt = await import("/src/bots/runtime.ts");
    await rt.send(id, "新开任务给交付版本增加导出功能");
    return window.calls.filter(c => c.botLink).map(c => c.cwd);
  }, id);
  assert.deepEqual(work, ["/code/harbor"]);
  await page.locator(".bot-tracker:visible button").filter({ hasText: "记忆" }).first().click();
  const card = page.locator(".bot-memory-card:visible").filter({ hasText: "工作会话纠正" });
  assert.match(await card.innerText(), /交付版本/);
  await card.getByText("删除").click();
  await card.waitFor({ state: "detached" });
  await page.reload({ waitUntil: "domcontentloaded" });
  await page.waitForFunction(() => window.reviews.length >= 1);
  assert.equal((await store.run({ kind: "read", id })).bot.memory.length, 0);
  assert.equal(await page.evaluate(() => window.calls.some(c => c.cmd === "personal_bot_summarize")), false);
  console.log("Bot project review: visible alert, local correction, restart, actual dispatch and deletion passed");
} finally {
  await browser?.close();
  store.close();
  await server.close();
}
