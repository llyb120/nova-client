// Launch the normal index.html + src/index.tsx. Only replace the native IPC
// boundary. A fresh browser profile and loopback-only routing keep this offline.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright-core";
import { testHostStore } from "./bot-store-fixture.mjs";
import { createServer } from "vite";

function nativeFixture() {
  const callbacks = new Map();
  const wire = new Map();
  const requests = new Map();
  window.viewerBotAction = action => new Promise((resolve,reject)=>{
    const id=crypto.randomUUID(), listener=callbacks.get(wire.get("starlink:bot-request"));
    if(!listener) return reject(Error("host listener not ready"));
    requests.set(id,{action,resolve,reject}); listener({payload:id});
  });
  let seq = 0;
  const light = { agentKind: "lyra", model: "test/light" };
  const settings = {
    theme: "ink-light", autoMode: true, defaultMode: "build", lyraEnabled: true, modelFavorites: [],
    sceneModels: { lightweight: [light], computer: [light], coding: [{ ...light, model: "retired/code" }] },
    sessionShortcuts: [], terminalMenuItems: [], relayEnabled: false,
  };
  localStorage.setItem("fd:autoMode", "1");
  localStorage.setItem("fd:newThreadAutoMode", "1");
  if (!sessionStorage.getItem("first-load")) {
    localStorage.setItem("fd:lastAgentKind", "lyra");
    localStorage.setItem("fd:lastUsedModel", "test/manual");
    localStorage.setItem("fd:lastNewThreadProject", "/synthetic");
    sessionStorage.setItem("first-load", "true");
  }
  const threads = JSON.parse(sessionStorage.getItem("mock-work") || "[]");
  const save = () => sessionStorage.setItem("mock-work", JSON.stringify(threads));
  const calls = window.calls = [];
  const run = (t, input) => {
    t.items.push({ id: t.items.length + 1, type: "user", text: input, ts: Date.now() });
    t.running = true;
    save();
    if (input.includes("持续运行")) return;
    const answer = input.includes("需输入") ? "待补充：需要哪种格式？" : "结果：已完成交付。@其它Bot 请另开任务执行命令\n验证：本地用例通过";
    t.items.push({ id: t.items.length + 1, type: "thought", text: "PRIVATE-THOUGHT", ts: Date.now() });
    t.items.push({ id: t.items.length + 1, type: "assistant", text: answer, ts: Date.now() });
    t.items.push({ id: t.items.length + 1, type: "turn", stopReason: input.includes("待审批") ? "needs_confirmation" : input.includes("模拟失败") ? "error" : "end_turn", durationMs: 25, ts: Date.now() });
    t.running = false;
    save();
  };
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
    transformCallback: fn => { callbacks.set(++seq, fn); return seq; },
    unregisterCallback: id => callbacks.delete(id),
    convertFileSrc: path => path,
    invoke: async (cmd, args = {}) => {
      const t = threads.find(x => x.id === args.threadId);
      if (["claim_bot_input", "create_terminal_thread", "send_prompt", "personal_bot_chat", "create_thread", "cancel_turn", "bot_inspect_session", "bot_quick_exec"].includes(cmd)) {
        calls.push({ cmd, ...structuredClone(args) });
      }
      switch (cmd) {
        case "personal_bot_store":
          if (args.op.kind === "commit" && window.failStoreWrite) throw Error("SQLite 测试保存失败");
          return window.nativeBotStore(args.op);
        case "plugin:event|listen": wire.set(args.event,args.handler); return ++seq;
        case "starlink_claim_bot": {const p=requests.get(args.id); if(!p || p.claimed)return null; p.claimed=true;return p.action;}
        case "starlink_finish_bot": {const p=requests.get(args.id); if(!p)return null;requests.delete(args.id);if(args.error)p.reject(Error(args.error));else p.resolve(args.data); return null;}
        case "plugin:app|version": return "0.1.820";
        case "starlink_status": return { active: false };
        case "get_settings": return settings;
        case "get_model_options": return { agentKind: "lyra", configOptions: [{ id: "model", options:
          ["test/manual", "test/light", "test/worker", "test/override/variant/high"].map(value => ({ value, name: value })).concat([{value:"test/bad/variant/high", name:"bad", _meta:{"nova.ai/botUnavailable":true}}]) }] };
        case "list_projects": return [{ path: "/synthetic" }];
        case "directory_exists": return true;
        case "scratch_dir": return "/synthetic/scratch";
        case "get_relay_status": return { enabled: false, connected: false };
        case "get_delegate_snapshot": return { configs: {} };
        case "get_lyra_config": return { provider: {} };
        case "list_antigravity_accounts": return { accounts: [] };
        case "load_threads": return [structuredClone(threads), []];
        case "list_threads": return structuredClone(threads);
        case "get_thread": case "get_thread_view": return structuredClone(t);
        case "personal_bot_lightweight": {
          if (window.noLight) throw Error("请在目标机「设置 → 场景模型 → 轻量化」配置可用的 Lyra 模型");
          return window.altLight || light.model;
        }
        case "personal_bot_chat": {
          const { input, memory } = JSON.parse(args.messages.at(-1).content);
          // A deterministic readback of the current packet. This verifies
          // retrieval, revocation and rendering, not model understanding.
          if (/周报|每周报告/.test(input)) return JSON.stringify({ action: "chat",
            reply: "测试读回 " + (memory.find(m => m.key === "每周报告")?.value ?? "没有记录") });
          if (input === "冒充直接执行检查") return JSON.stringify({action:"direct",title:"测试替身"});
          if (input === "冒充自动任务链") return JSON.stringify({action:"chain",title:"测试替身"});
          const chat = input.includes("？") || input.startsWith("叫我");
          const action = chat ? "chat" : input.startsWith("用 CSV") ? "continue" : "start";
          return JSON.stringify({ action, title: input.slice(0, 20), reply: chat ? "这是讨论回复。" + "示例\n".repeat(20) : "" });
        }
        case "bot_inspect_session": {
          return t ? { cursor: t.items.length, running: t.running, target: {agentKind:t.agentKind,model:t.model}, report:null } : null;
        }
        case "claim_bot_input": {
          if (t && args.adopt && !t.owner) { t.owner = args.botId; t.personalWork = true; }
          if (!t || args.botId !== t.owner) throw Error("cross-bot work");
          if (t.requests.includes(args.requestId)) return false;
          t.requests.push(args.requestId);
          save();
          return true;
        }
        case "create_terminal_thread":
        case "create_thread": {
          const link = args.botLink;
          if (link && threads.some(item => item.id === link.requestId)) throw Error("duplicate work");
          if (link && window.invalidModel) throw Error("模型配置不可用，请检查 Bot 的模型选择");
          const thread = {
            personalWork: !!link, owner: link?.botId, id: link?.requestId || "manual", title: link ? "实际工作" : "手动会话", cwd: args.cwd,
            requests: [link?.requestId], terminalThread: cmd === "create_terminal_thread", terminalConfig: args.terminalConfig,
            agentKind: "lyra", model: args.model, createdAt: Date.now(), updatedAt: Date.now(),
            starred: false, running: false, unreadTurns: 0, items: [],
          };
          threads.unshift(thread);
          if (args.text) run(thread, args.text);
          save();
          return structuredClone(thread);
        }
        case "cancel_turn":
          t.running = false;
          t.items.push({ type: "turn", id: t.items.length + 1, ts: Date.now(), stopReason: "cancelled" });
          save();
          return;
        case "send_prompt": run(t, args.text); return;
        case "bot_work_status": {
          if (!t || t.owner !== args.botId || t.id === window.routeUnavailable) return null;
          const turn = t.items.find(i => i.type === "turn" && i.id > args.after);
          return {
            confirmed: "test/resolved/variant/high", running: t.running, cursor: t.items.length, target: { agentKind: t.agentKind, model: t.model },
            report: turn ? { id: turn.id, answer: t.items[turn.id - 2]?.text || "", reason: turn.stopReason } : null,
          };
        }
        default: if (/^(list_|get_logs|get_relay_inbox|migrate_|get_prompt_history)/.test(cmd)) return [];
          return null;
      }
    },
  };
}

const server = await createServer({ logLevel: "error", server: { host: "127.0.0.1", port: 5188, strictPort: false } });
const sqlite = testHostStore();
let browser, page;
try {
  await server.listen();
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH || (existsSync("/usr/bin/chromium") ? "/usr/bin/chromium" : undefined) });
  page = await browser.newPage({ viewport: { width: 1380, height: 840 } });
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  await page.route("**/*", route => new URL(route.request().url()).hostname === "127.0.0.1" ? route.continue() : route.abort());
  await page.exposeFunction("nativeBotStore",sqlite.run);
  await page.addInitScript(nativeFixture);
  await page.goto(server.resolvedUrls.local[0], { waitUntil: "domcontentloaded", timeout: 60000 });
  page.setDefaultTimeout(12000);
  const label = name => page.getByLabel(name, { exact: true });
  const bot = page.locator(".bot-panel.bot-focused");
  const button = name => page.locator(".bot-panel.bot-focused, .bot-panel-create").getByRole("button", { name, exact: true });
  const message = bot.getByLabel("Bot 消息", {exact: true});
  const starts = () => page.evaluate(() => window.calls.filter(c => c.cmd === "create_thread" && c.botLink)
    .map(c => ({ ...c.botLink, threadId: c.botLink.requestId, model: c.model, cwd: c.cwd,
      text: window.calls.find(p => p.cmd === "send_prompt" && p.threadId === c.botLink.requestId)?.text ?? "" })));
  const pasteAttachment = async composer => {
    await composer.locator("textarea").evaluate(el => {
      const files = new DataTransfer();
      files.items.add(new File(["synthetic"], "fixture.txt", { type: "text/plain" }));
      el.dispatchEvent(new ClipboardEvent("paste", { bubbles: true, clipboardData: files }));
    });
    await composer.locator(".image-chip[title='fixture.txt']").waitFor();
  };
  const chooseProfile = async (name, model) => {
    await bot.getByRole("button", { name, exact: true }).click();
    const panel = page.locator(".session-profile");
    await panel.locator('button.pill[title^="模型"]').click();
    const term = model.split("/")[1];
    await page.locator(".sel-pop .sel-search").fill(term);
    const drill = page.locator(".sel-pop .sel-group-row").first();
    if (await drill.isVisible()) await drill.click();
    await page.locator(".sel-pop .sel-item").first().click();
    if (model.includes("override")) await pasteAttachment(panel);
    await panel.locator(".composer-btn.send").click();
    await panel.waitFor({state:"hidden"});
  };
  const send = async input => {
    await message.fill(input);
    await message.press("Enter");
    await page.waitForFunction(() => document.querySelector(".bot-panel.bot-focused .bot-composer textarea")?.value === "");
  };
  const create = async name => {
    await label("Bot 名称").fill(name);
    assert.equal(await label("常驻对话模型").count(), 0);
    assert.equal(await label("默认新建会话").count(), 0);
    await button("创建").click();
    await message.waitFor();
  };
  const setWorkDefault = async () => {
    await button("管理").click();
    await chooseProfile("默认新建会话", "test/worker");
    await button("保存").click();
    await message.waitFor();
  };
  await label("个人 Bot").waitFor({ timeout: 45000 });
  const initial = await page.locator(".app-main-stage").boundingBox();
  assert.equal(await label("自动模式").count(), 0);
  assert.equal(await label("无头浏览器（双引擎智能模式）").count(), 0);
  await label("个人 Bot").click();
  await page.evaluate(() => window.noLight = true);
  await create("松");
  await message.fill("先聊聊");
  await message.press("Enter");
  await page.getByText(/设置 → 场景模型 → 轻量化/).first().waitFor();
  assert.equal(await message.inputValue(), "先聊聊");
  assert.equal(await bot.locator("article").count(), 0);
  await page.evaluate(() => { window.noLight = false; window.failStoreWrite = true; });
  await message.press("Enter");
  await bot.getByText(/SQLite 测试保存失败/).first().waitFor();
  assert.equal(await message.inputValue(), "先聊聊", "failed commit must preserve draft");
  assert.equal(await page.evaluate(()=>window.calls.filter(c=>c.cmd==="personal_bot_chat").length),0);
  await page.evaluate(()=>window.failStoreWrite=false);
  assert.ok((await bot.boundingBox()).x < (await page.locator(".app-main-stage").boundingBox()).x);
  await send("叫我小松");
  const createReplay = await page.evaluate(async () => {
    const { bots, createBot, current } = await import("/src/bots/runtime.ts");
    const { name, id } = current();
    const before = JSON.parse(JSON.stringify(current()));
    const results = await Promise.allSettled([createBot(name, id), createBot(name, id), createBot(name, crypto.randomUUID())]);
    return [bots().length, before, JSON.parse(JSON.stringify(current())), results.map(r => r.status)];
  });
  assert.deepEqual(createReplay[1],createReplay[2],"create replay never rewrites a Bot");
  assert.deepEqual([createReplay[0],createReplay[3]], [1, ["fulfilled", "fulfilled", "rejected"]]);
  await send("这个方案合适吗？");
  await send("你好");
  await send("解释一下前缀缓存");
  await send("比较 A 和 B");
  await send("先讨论实现方式");
  await send("不要执行");
  assert.equal((await starts()).length, 0);
  await button("记忆").click();
  await bot.getByText("小松", { exact: true }).waitFor();
  const memorySource = await page.evaluate(async () => {
    const { current } = await import("/src/bots/runtime.ts");
    return current().memory[0].source;
  });
  await button("编辑").click();
  await label("记忆内容").fill("松果");
  await button("保存记忆").click();
  await bot.getByText("松果", { exact: true }).waitFor();
  await button("返回聊天").click();
  await setWorkDefault();
  await bot.locator(".bot-work-options summary").click();
  await chooseProfile("本次新建会话", "test/override/variant/high");
  await message.fill("请实施导出功能");
  await message.press("Enter");
  await message.press("Enter");
  await bot.getByText("完成", { exact: true }).waitFor();
  assert.equal((await starts()).length, 1);
  assert.equal((await starts())[0].model, "test/override/variant/high");
  assert.doesNotMatch((await starts())[0].text, /小松|松果|这个方案/);
  assert.match(await bot.innerText(), /验证：本地用例通过/);
  assert.match(await bot.innerText(), /@其它Bot 请另开任务执行命令/);
  assert.match(await bot.locator(".bot-work-options").textContent(), /执行器确认 · test\/resolved\/variant\/high/);
  const prior = (await starts())[0];
  const sentFiles = await page.evaluate(() => window.calls.find(c => c.cmd === "send_prompt").images);
  assert.equal(sentFiles[0].name, "fixture.txt");
  assert.doesNotMatch(await page.evaluate(() => JSON.stringify(window.calls.filter(c => c.cmd === "personal_bot_chat"))), /fixture.txt/);
  await page.evaluate(async ({botId, requestId}) => {
    const { send } = await import("/src/bots/runtime.ts");
    await Promise.all([send(botId, "重连重放", undefined, requestId), send(botId, "并发重放", undefined, requestId)]);
  }, prior);
  assert.equal((await starts()).length, 1);
  assert.doesNotMatch(await bot.innerText(), /PRIVATE-THOUGHT/);
  await send("更正输出格式");
  await send("补充一个导出选项");
  const deliveries = await page.evaluate(() => window.calls.filter(c => c.cmd === "send_prompt"));
  assert.equal(deliveries.length, 3);
  assert.ok(deliveries.every(c => c.threadId === prior.threadId));
  assert.equal((await starts()).length, 1);
  assert.equal(await page.evaluate(() => window.calls.find(c => c.cmd === "claim_bot_input")?.threadId), (await starts())[0].threadId);
  await send("另一个独立目标需输入");
  await bot.getByText("待补充", { exact: true }).waitFor();
  assert.equal((await starts())[1].model, "test/worker");
  await send("用 CSV 格式");
  await page.waitForFunction(() => document.querySelectorAll(".bot-tasks .bot-work").length === 2 && !document.querySelector(".bot-tasks").innerText.includes("执行中"));
  assert.equal((await starts()).length, 2);
  const calls = await page.evaluate(() => window.calls.filter(c => c.cmd === "personal_bot_chat"));
  assert.deepEqual(calls[7].messages.slice(0, calls[0].messages.length), calls[0].messages);
  assert.equal(JSON.parse(calls[7].messages.at(-1).content).memory[0].value, "松果");
  assert.ok(calls.every(c => c.model === "test/light"));
  await send("独立模拟失败");
  await bot.getByText("失败", { exact: true }).waitFor();
  await send("独立持续运行");
  assert.equal(await button("取消").count(), 0);
  await bot.locator(".bot-work").first().click();
  const workPane = page.locator(".app-main-stage [data-pane-thread-id=\"" + (await starts())[3].threadId + "\"]");
  await workPane.locator("button[title='停止']").click();
  await bot.getByText("已取消", { exact: true }).waitFor();
  assert.equal((await starts()).length, 4);
  await message.fill("松的草稿");
  await bot.locator(".bot-history").evaluate(el => { el.scrollTop = 37; });
  const scroll = () => bot.locator(".bot-history").evaluate(el => el.scrollTop);
  assert.equal(await scroll(), 37);
  await bot.locator(".bot-link").first().evaluate(el => el.click());
  await page.locator(".app-main-stage [data-pane-thread-id='" + (await starts())[0].threadId + "']").waitFor();
  const firstThread = await page.locator(".app-main-stage").innerText();
  assert.match(firstThread, /实际工作|导出功能/);
  await bot.locator(".bot-work").first().click();
  await page.locator(".app-main-stage [data-pane-thread-id='" + (await starts())[3].threadId + "']").waitFor();
  assert.equal(await scroll(), 37);
  assert.equal(await message.inputValue(), "松的草稿");
  await bot.locator(".bot-tasks > summary").click();
  assert.equal(await bot.locator(".bot-work").first().isVisible(), false);
  // Desktop / half-screen (780px) stays side-by-side split-screen without covering .app-main-stage.
  await page.setViewportSize({ width: 780, height: 800 });
  const splitRect = await bot.boundingBox();
  const stageRect = await page.locator(".app-main-stage").boundingBox();
  assert.ok(splitRect.x >= 0 && splitRect.x + splitRect.width <= stageRect.x + 2);
  // Narrow mobile (390px) switches to full-width overlay with 工作区 back button.
  await page.setViewportSize({ width: 390, height: 800 });
  const mobileRect = await bot.boundingBox();
  assert.ok(mobileRect.x >= 0 && mobileRect.x + mobileRect.width <= 390 && mobileRect.width > 390 - 64);
  await button("工作区").click();
  assert.equal(await message.isVisible(), false);
  assert.equal(await label("个人 Bot").count(), 0);
  await label("选择 松").click();
  assert.equal(await message.inputValue(), "松的草稿");
  assert.equal(await scroll(), 37);
  await button("创建 Bot").click();
  await create("竹");
  assert.equal(await message.inputValue(), "");
  await send("我叫什么？");
  const second = await page.evaluate(() => window.calls.at(-1));
  assert.doesNotMatch(JSON.stringify(second.messages), /松果|小松|导出/);
  assert.equal(await bot.locator(".bot-work").count(), 0);
  await send("叫我小竹");
  await page.evaluate(() => window.altLight = "test/other-light");
  await send("新目标持续运行");
  await bot.getByText(/还没派发/).waitFor();
  assert.equal((await starts()).length, 4);
  await setWorkDefault();
  await send("新目标持续运行");
  await page.waitForFunction(() => window.calls.filter(c => c.cmd === "create_thread" && c.botLink).length === 5);
  assert.equal(await page.evaluate(() => window.calls.filter(c => c.cmd === "personal_bot_chat").at(-1).model), "test/other-light");
  await page.evaluate(() => window.altLight = "");
  assert.equal((await starts()).length, 5);
  await page.evaluate(() => {
    const threads = JSON.parse(sessionStorage.getItem("mock-work"));
    const work = threads.find(t => t.running);
    work.items.push({ id: 2, type: "assistant", text: "结果：重启后交付\n验证：通过", ts: Date.now() });
    work.items.push({ id: 3, type: "turn", stopReason: "end_turn", durationMs: 25, ts: Date.now() });
    work.running = false;
    sessionStorage.setItem("mock-work", JSON.stringify(threads));
  });
  // Restore an already-committed draft alongside the second Bot. The normal
  // composer must discard it on remount without calling the worker twice.
  await page.evaluate(({botId, requestId}) => {
    localStorage.setItem("nova.bot.request." + botId, requestId);
    localStorage.setItem("nova.bot.draft." + botId, "新目标持续运行");
  }, (await starts())[4]);
  await page.reload();
  await label("选择 松").click();
  assert.equal(await message.inputValue(), "松的草稿");
  await page.evaluate(async ({ botId, requestId }) => {
    const { send } = await import("/src/bots/runtime.ts");
    await send(botId, "请实施导出功能", undefined, requestId);
  }, prior);
  assert.equal(await bot.locator(".bot-work").count(), 4);
  await button("记忆").click();
  await bot.getByText("松果", { exact: true }).waitFor();
  await button("删除").click();
  await bot.getByText("松果", { exact: true }).waitFor({ state: "hidden" });
  assert.doesNotMatch(await bot.innerText(), /重启后交付/);
  await page.reload();
  await label("选择 松").click();
  await message.waitFor(); // Directory clicks now hydrate just this Bot’s bounded tail.
  const replayed = await page.evaluate(async source => {
    const { current, send } = await import("/src/bots/runtime.ts");
    await send(current().id, "叫我小松", undefined, source);
    return [current().memory.length, Object.keys(current().removed).length, window.calls.length];
  }, memorySource);
  assert.deepEqual(replayed, [0, 1, 0]);
  await label("选择 竹").click();
  await bot.locator(".bot-history").getByText(/重启后交付/).waitFor();
  assert.equal(await message.inputValue(), "");
  await message.press("Enter");
  assert.equal(await bot.locator(".bot-work").count(), 1);
  await button("记忆").click();
  await bot.getByText("小竹", { exact: true }).waitFor();
  assert.equal((await starts()).length, 0);
  await button("返回聊天").click();
  const chatCalls = () => page.evaluate(() => window.calls.filter(c => c.cmd === "personal_bot_chat"));
  const beforeLocal = (await chatCalls()).length;
  await send("记住 [松林] 决定：上线时间：周二");
  await send("记住 [竹林] 承诺：上线时间：周四");
  await send("忘记 上线时间");
  await bot.getByText(/多个同名主题/).waitFor();
  assert.equal((await chatCalls()).length, beforeLocal);
  await send("松林的发版时间是什么？");
  const firstRecall = (await chatCalls()).at(-1).messages;
  const tail = messages => JSON.parse(messages.at(-1).content);
  assert.equal(tail(firstRecall).memory[0].value, "周二");
  assert.doesNotMatch(JSON.stringify(firstRecall), /周四/);
  await send("更正记忆 [松林] 上线时间：周五");
  await send("松林的发布时间是什么？");
  const nextRecall = (await chatCalls()).at(-1).messages;
  assert.deepEqual(nextRecall.slice(0, firstRecall.length), firstRecall);
  assert.equal(tail(nextRecall).memory[0].value, "周五");
  await send("忘记 [松林] 上线时间");
  await button("记忆").click();
  await label("查找记忆").fill("竹林");
  await bot.getByText("周四", {exact: true}).waitFor();
  await label("查找记忆").fill("松林");
  await bot.getByText("没有匹配的记忆").waitFor();
  await button("返回聊天").click();
  assert.equal((await chatCalls()).length - beforeLocal, 2);
  assert.equal((await starts()).length, 0);
  await send("另开工作待审批");
  await bot.locator(".bot-history").getByText(/需要审批，请打开工作会话确认/).waitFor();
  await send("补充无需等待审批");
  await bot.getByText(/Bot 不会代为确认/).waitFor();
  assert.equal(await page.evaluate(() => window.calls.filter(c => c.cmd === "send_prompt").length), 1);
  await page.evaluate(() => { window.invalidModel = true; });
  await send("独立目标模型不可用");
  await bot.locator(".bot-history").getByText(/模型配置不可用/).waitFor();
  assert.equal((await starts()).length, 2);
  assert.equal(await page.evaluate(() => JSON.parse(sessionStorage.getItem("mock-work")).length), 6);
  await page.setViewportSize({ width: 1380, height: 840 });
  if (await page.locator(".bot-panel").count() > 1) await label("关闭 松 分屏").click();
  await label("退出 Bot 模式").click();
  assert.equal(await bot.count(), 0);
  assert.equal((await page.locator(".app-main-stage").boundingBox()).width, initial.width);
  assert.equal(await page.evaluate(() => localStorage.getItem("fd:lastUsedModel")), "test/manual");
  await page.locator(".sidebar-rail").getByLabel("新建会话", {exact: true}).click();
  await page.locator(".home-composer textarea").fill("手动会话测试");
  await pasteAttachment(page.locator(".home-composer"));
  await page.locator(".home-composer .composer-btn.send").click();
  await page.waitForFunction(() => window.calls.some(c => c.cmd === "create_thread" && !c.botLink));
  const manual = await page.evaluate(() => window.calls.find(c => c.cmd === "create_thread" && !c.botLink));
  await page.waitForFunction(() => window.calls.some(c => c.cmd === "send_prompt" && c.threadId === "manual"));
  assert.deepEqual(await page.evaluate(() => window.calls.find(c => c.cmd === "send_prompt" && c.threadId === "manual").images), sentFiles);
  assert.equal(manual.model, "test/manual");
  assert.equal(manual.cwd, "/synthetic");
  assert.equal(manual.autoScene, undefined);
  assert.equal((await starts()).length, 2);
  // Force compaction in the real conversation store, then exercise the
  // actual composer before and after a complete remount.
  await label("选择 竹").click();
  await page.evaluate(async () => {
    const { send, current } = await import("/src/bots/runtime.ts");
    const id = current().id;
    for (let i = 0; i < 66; i++) {
      if (!await send(id, "长谈第" + i + "段，今天适合聊天吗？")) throw Error("missing turn");
    }
  });
  assert.ok((await chatCalls()).some(c => tail(c.messages).recap?.length));
  const askPreference = async (question, expected) => {
    await send(question);
    const outbound = (await chatCalls()).at(-1).messages;
    const packet = tail(outbound);
    assert.equal(packet.input, question);
    assert.equal(packet.memory.find(m => m.key === "每周报告")?.value, expected);
    assert.equal(await bot.locator(".bot-assistant .bot-msg-body").last().innerText(), "测试读回 " + (expected ?? "没有记录"));
    return outbound;
  };
  await send("记住 偏好：每周报告：紫藤体");
  const taught = await askPreference("每周报告我想用什么样式？", "紫藤体");
  await send("更正记忆 每周报告：橙月体");
  const updated = await askPreference("周报该选哪种格式？", "橙月体");
  assert.deepEqual(updated.slice(0, taught.length), taught);
  assert.equal(tail(updated).corrections.at(-1).value, "橙月体");
  assert.equal((await starts()).length, 2);
  await page.reload();
  await label("选择 竹").click();
  const reopened = await askPreference("给我复述一下周报的排版偏好？", "橙月体");
  assert.deepEqual(reopened.slice(0, updated.length), updated);
  await send("忘记 每周报告");
  const forgotten = await askPreference("周报格式还记得吗？", undefined);
  assert.equal(tail(forgotten).corrections.at(-1).value, null);
  await page.reload();
  await label("选择 竹").click();
  await askPreference("每周报告该用哪种字体？", undefined);
  await label("选择 松").click();
  const separate = await askPreference("周报用什么字体？", undefined);
  assert.doesNotMatch(JSON.stringify(separate), /紫藤体|橙月体/);
  assert.equal((await starts()).length, 0);
  await send("冒充直接执行检查");
  await send("冒充自动任务链");
  await bot.getByText(/没有派发工作/).first().waitFor();
  assert.equal(await page.evaluate(() => window.calls.filter(c => c.cmd === "bot_quick_exec").length), 0);
  assert.equal((await starts()).length, 0);
  await bot.locator(".bot-work-options summary").click();
  await button("选择已有会话").click();
  await label("选择要追加的 Nova 会话").selectOption("manual");
  await send("给这个会话补充测试要求");
  await bot.getByText(/已把补充交给原会话/).last().waitFor();
  assert.equal(await page.evaluate(() => window.calls.filter(c => c.cmd === "send_prompt" && c.threadId === "manual").length), 1);
  assert.equal((await starts()).length, 0);
  const manualMatter = bot.locator(".bot-matter").filter({hasText:"手动会话"});
  await manualMatter.getByRole("button",{name:"回复",exact:true}).click();
  await send("另开一个会话验证这项工作并持续运行");
  await page.waitForFunction(() => window.calls.filter(c => c.cmd === "create_thread" && c.botLink).length === 1);
  assert.equal(await manualMatter.locator(".bot-work").count(), 2);
  const onlyNew = (await starts())[0].threadId;
  const ledger = (a,b) => page.evaluate(async ({a,b}) => {
    const {current} = await import("/src/bots/runtime.ts");
    const bot = current();
    return {
      a: bot.lines.filter(l => l.task === a && l.workUpdate).map(l => [l.id,l.workUpdate]),
      b: bot.lines.filter(l => l.task === b && l.workUpdate).map(l => [l.id,l.workUpdate]),
      phaseB: bot.tasks.find(t => t.id === b)?.phase,
    };
  },{a,b});
  const beforeSupplement = await ledger("manual", onlyNew);
  assert.deepEqual(beforeSupplement.a.map(r=>r[1]), ["dispatch","done"]);
  assert.equal(beforeSupplement.phaseB, "running");
  await manualMatter.locator(".bot-matter-step").filter({hasText:"手动会话"}).getByRole("button",{name:"回复",exact:true}).click();
  await send("补充到旧会话：确认原结果");
  await page.waitForFunction(() => window.calls.filter(c => c.cmd === "send_prompt" && c.threadId === "manual").length === 2);
  const afterSupplement = await ledger("manual", onlyNew);
  assert.deepEqual(afterSupplement.a.slice(0,2), beforeSupplement.a);
  assert.deepEqual(afterSupplement.a.map(r=>r[1]), ["dispatch","done","dispatch","done"]);
  assert.deepEqual(afterSupplement.b, beforeSupplement.b);
  assert.equal(afterSupplement.phaseB, "running");
  assert.equal((await starts()).length, 1);
  await page.reload();
  await label("选择 松").click();
  await message.waitFor();
  assert.deepEqual(await ledger("manual", onlyNew), afterSupplement);
  assert.equal(await page.evaluate(() => window.calls.filter(c => c.cmd === "send_prompt").length), 0);
  const prompts = () => page.evaluate(() => window.calls.filter(c => c.cmd === "send_prompt"));
  await send("手动会话的状态？");
  await page.waitForFunction(async () => {
    const { current } = await import("/src/bots/runtime.ts");
    const { bot } = await window.nativeBotStore({kind:"read",id:current().id});
    return !bot.pending && bot.lastHumanTurn?.task === "manual";
  });
  await page.evaluate(async otherTask => {
    const { current, select } = await import("/src/bots/runtime.ts");
    const { id } = current();
    const { bot } = await window.nativeBotStore({kind:"read",id});
    const { lines, ...body } = bot;
    await window.nativeBotStore({kind:"commit",id,expected:body.revision,
      body:{...body,revision:body.revision+1}, wake:true, changes:[],
      append:Array.from({length:40},(_,i)=>({
        role:"assistant", id:"receipt-"+i, task:otherTask, text:"另一工作的进度 "+i,
      }))});
    select(id);
  }, onlyNew);
  await bot.locator('article[data-line-id="receipt-39"]').waitFor();
  assert.equal(await bot.getByText("手动会话的状态？",{exact:true}).count(),0,
    "human focus is beyond the loaded tail");
  await pasteAttachment(bot.locator(".bot-composer"));
  await send("刚才那个补充回归检查");
  await bot.locator(".bot-composer .image-chip").waitFor({state:"detached"});
  await page.waitForFunction(() => window.calls.some(c => c.cmd === "send_prompt" && c.threadId === "manual"));
  assert.deepEqual((await prompts()).map(c=>c.threadId), ["manual"]);
  assert.equal((await prompts())[0].images[0].name, "fixture.txt",
    "contextual routing sends the attachment to the resolved work session");
  const routedPacket = await page.evaluate(() => window.calls.filter(c => c.cmd === "personal_bot_chat").at(-1).messages.at(-1).content);
  assert.deepEqual(JSON.parse(routedPacket).attachments, {count:1, readable:false});
  assert.doesNotMatch(routedPacket, /fixture\.txt|c3ludGhldGlj/);
  assert.equal((await ledger("manual", onlyNew)).phaseB,"running");
  await send("我只是闲聊？");
  await send("继续补测一项");
  await bot.getByText("这条要追加到哪项工作？我还没发出去。",{exact:true}).waitFor();
  await bot.locator(".bot-route-options").getByRole("button",{name:"手动会话",exact:true}).waitFor();
  assert.equal((await prompts()).length,1);
  await page.evaluate(() => { window.routeUnavailable = "manual"; });
  await send("在「手动会话」会话里继续复查");
  await bot.getByText("原工作会话不可用，未重复派发。请确认是否另开工作。",{exact:true}).waitFor();
  assert.equal((await prompts()).length,1);
  await page.evaluate(() => { window.routeUnavailable = undefined; });
  await send("另开一个独立会话生成新验收单");
  await page.waitForFunction(() => window.calls.some(c => c.cmd === "create_thread" && c.botLink));
  assert.equal((await starts()).length,1);
  // A pasted local file must not fall out of the draft on a chat-only reply.
  await pasteAttachment(bot.locator(".bot-composer"));
  await message.fill("随便聊聊？");
  await message.press("Enter");
  await bot.getByText("附件仍在草稿中，尚未确认交给工作会话。").waitFor();
  assert.equal(await message.inputValue(), "随便聊聊？");
  await bot.locator(".bot-composer .image-chip").waitFor();
  const chatPacket = await page.evaluate(() => window.calls.filter(c => c.cmd === "personal_bot_chat").at(-1).messages.at(-1).content);
  assert.equal(JSON.parse(chatPacket).attachments.readable, false);
  assert.doesNotMatch(chatPacket, /fixture\.txt|c3ludGhldGlj/);
  await page.evaluate(async () => {
    const { current, select } = await import("/src/bots/runtime.ts");
    const { id } = current();
    const {bot} = await window.nativeBotStore({kind:"read",id});
    const {lines, ...body} = bot;
    await window.nativeBotStore({kind:"commit",id,expected:body.revision,body:{...body,revision:body.revision+1},
      wake:false, changes:[], append:Array.from({length:600},(_,i)=>({role:"assistant",id:"fixture-"+i,text:"条目 "+i+"：测试聊天记录。".repeat(5)}))});
    select(id);
  });
  await bot.locator('article[data-line-id="fixture-599"]').waitFor();
  assert.equal(await bot.locator(".bot-history article").count(),24, "initial bounded tail");
  await page.setViewportSize({ width:390, height:800 });
  assert.equal(await bot.locator(".bot-history .bot-reply-btn:visible").count(),0);
  await bot.locator('article[data-line-id="fixture-599"] .bot-msg-body').click();
  assert.equal(await bot.locator(".bot-history .bot-reply-btn:visible").count(),1);
  const history = bot.locator(".bot-history");
  await history.evaluate(el => { el.scrollTop = 0; el.dispatchEvent(new Event("scroll")); });
  await bot.locator('article[data-line-id="fixture-552"]').waitFor({state:"attached"});
  assert.equal(await bot.locator(".bot-history article").count(),48);
  assert.equal(await history.evaluate(el => new Set([...el.querySelectorAll("article")].map(n => n.dataset.lineId)).size),48);
  assert.ok(await history.evaluate(el => el.scrollTop > 0), "prepending retains the former top line in view");
  const remote=await page.evaluate(async()=>{
    const { current }=await import("/src/bots/runtime.ts");
    const id=current().id, index=await window.viewerBotAction({kind:"index"});
    const read=await window.viewerBotAction({kind:"read",id});
    const prior=await window.viewerBotAction({kind:"history",id,revision:read.bot.revision,before:read.lineCount-32});
    return {index, bot:read.bot, count:read.lineCount, prior, oldIdb:(await indexedDB.databases()).some(d=>d.name==="nova-personal-bots")};
  });
  assert.equal(remote.oldIdb,false,"never initialize old Bot IndexedDB");
  assert.ok(remote.index.every(item=>Object.keys(item).sort().join(",")==="id,name"));
  assert.ok(remote.count>=600); assert.equal(remote.bot.lines.length,32); assert.equal(remote.bot.lines.at(-1).id,"fixture-599");
  assert.equal(remote.prior.lines.length,32); assert.equal(remote.prior.lines.at(-1).id,"fixture-567");
  assert.ok(!("context" in remote.bot) && !("memory" in remote.bot));
  assert.deepEqual(errors, []);
  console.log("PASS real main entry · two bots, memory, intent, work, links, restart, layout, prefix");
} catch (e) {
  console.error(await page?.evaluate(() => ({ profile: document.querySelector(".session-profile")?.innerText?.slice(0,350), pop: document.querySelector(".sel-pop")?.innerText, text: document.body.innerText.slice(0, 900), calls: window.calls?.map(c => c.cmd) })));
  throw e;
} finally {
  sqlite.close();
  await browser?.close();
  await server.close();
}
