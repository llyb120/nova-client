// Real Nova composer + paired Starlink host request handler. Only native
// storage, provider replies and the relay transport use deterministic fixtures.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";
const server=await createServer({logLevel:"error",server:{host:"127.0.0.1",port:5204,strictPort:false}});
const store=testHostStore();
let browser;
try {
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH||(existsSync("/usr/bin/chromium")?"/usr/bin/chromium":undefined)});
  const page=await browser.newPage({viewport:{width:1500,height:840}});
  await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
  await page.exposeFunction("nativeBotStore",store.run);
  await page.addInitScript(nativeFixture);
  await page.addInitScript(()=>{
    const api=window.__TAURI_INTERNALS__, base=api.invoke;
    api.invoke=async(cmd,a)=>{
      if(cmd==="vega_action") return {available:false,status:"empty",targets:[],tasks:[]};
      if(cmd==="take_restore_bots"){
        const raw=sessionStorage.getItem("mock-restore-bots");
        sessionStorage.removeItem("mock-restore-bots");
        return raw===null ? null : JSON.parse(raw);
      }
      if(cmd==="apply_staged_update"){
        window.calls.push({cmd,...structuredClone(a||{})});
        return null;
      }
      const result=await base(cmd,a);
      if(cmd==="get_settings") result.terminalMenuItems=[{id:"agy1",mode:"antigravity",name:"反重力 CLI",bypassPermissions:false}];
      return result;
    };
  });
  await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
  page.setDefaultTimeout(8000);
  await page.waitForFunction(async () => !!(await import("/src/store.ts")).state.settings);
  page.on("pageerror", e => console.error(e.message));
  const id = await page.evaluate(async () => {
    const api = window.__TAURI_INTERNALS__, base = api.invoke;
    const rt = await import("/src/bots/runtime.ts");
    const {refreshThreads} = await import("/src/store.ts");
    const brains = new Map();
    let hold = true;
    api.invoke = async (cmd,a={}) => {
      if (cmd === "create_thread" && a.botBrain) {
        const t = await base(cmd,a);
        brains.set(t.id,t);
        return structuredClone(t);
      }
      if (cmd === "get_thread" && brains.has(a.threadId)) return structuredClone(brains.get(a.threadId));
      if (cmd === "send_prompt" && brains.has(a.threadId)) {
        const t = brains.get(a.threadId);
        const input = a.text.split("【用户消息】\n").at(-1);
        const push = item => t.items.push({id:t.items.length+1,...item});
        const action = (kind, rawInput) => {
          push({type:"tool",kind,status:"completed",rawInput});
          push({type:"turn",stopReason:"bot_handoff"});
        };
        push({type:"user",text:a.text});
        if (input === "另开任务检查配色") {
          // The native turn finishes after the WebView's last observation.
          // Only the next renderer can see that completed handoff.
          t.running = true;
          const threads = JSON.parse(sessionStorage.getItem("mock-work"));
          const late = structuredClone(t);
          late.running = false;
          late.items.push({id:late.items.length+1,type:"tool",kind:"bot_dispatch",status:"completed",rawInput:{action:"start"}});
          late.items.push({id:late.items.length+1,type:"turn",stopReason:"bot_handoff"});
          sessionStorage.setItem("mock-work", JSON.stringify(threads.map(row=>row.id===late.id ? late : row)));
          window.savedTurn = true;
        } else if (input === "导出每周统计") {
          t.running = true;
          window.decide = () => {
            action("bot_ask",{question:"用哪种格式导出？",options:["CSV","JSON"]});
            t.running = false;
          };
        } else if (input === "查历史会话里的统计") {
          action("bot_history",{query:"统计"});
        } else if (input === "在吗") {
          push({type:"assistant",text:"我在。"});
          push({type:"turn",stopReason:"end_turn"});
        } else action("bot_dispatch",{action: input === "CSV" ? "start" : "continue"});
        return;
      }
      if (cmd === "create_thread" && a.botLink && hold) {
        hold = false;
        await new Promise(resolve => { window.releaseWork = resolve; });
      }
      if (cmd === "search_threads") {
        return [{threadId:"manual",hits:[{snippet:"每周统计表"}]}, ...[...brains.keys()].map(threadId=>({threadId,hits:[{snippet:"hidden prompt"}]}))];
      }
      if (cmd === "bot_work_status" && a.threadId === window.terminal) return {running:true,cursor:0,target:{agentKind:"lyra",model:""}};
      if (cmd === "create_terminal_thread") window.terminal = a.botLink?.requestId;
      return base(cmd,a);
    };
    await base("create_thread", {model:"test/manual",cwd:"/synthetic"});
    await refreshThreads();
    const id = await rt.prepareBotCreate();
    await rt.createBot("工作助手",id);
    await rt.saveBot({name:"工作助手",remember:false},id,rt.bots().find(b=>b.id===id).revision);
    rt.select(id);
    window.botState = () => rt.bots().find(b=>b.id===id);
    return id;
  });
  const box = page.getByLabel("Bot 消息",{exact:true});
  const send = async text => { await box.fill(text); await box.press("Enter"); };
  const history = page.locator(".bot-history");
  const tracker = page.locator(".bot-tracker");
  const mattersTrigger = page.locator(".bot-matters-trigger");
  // Without prior user selection, the right matters sidebar defaults to collapsed without writing storage.
  await tracker.waitFor({ state: "hidden" });
  await mattersTrigger.waitFor({ state: "visible" });
  assert.equal(await mattersTrigger.getAttribute("aria-expanded"), "false");
  assert.equal(await page.evaluate(async () => localStorage.getItem((await import("/src/bots/runtime.ts")).BOT_MATTERS_OPEN_STORAGE_KEY)), null);
  await mattersTrigger.click();
  await tracker.waitFor({ state: "visible" });
  assert.equal(await mattersTrigger.getAttribute("aria-expanded"), "true");
  assert.equal(await page.evaluate(async () => localStorage.getItem((await import("/src/bots/runtime.ts")).BOT_MATTERS_OPEN_STORAGE_KEY)), "true");
  const chatBox = await page.locator(".bot-chat-column").boundingBox();
  const trackerBox = await tracker.boundingBox();
  assert.ok(chatBox && trackerBox && trackerBox.x >= chatBox.x + chatBox.width - 4,
    `Matters panel must stay to the right of Bot chat (chat=${JSON.stringify(chatBox)}, tracker=${JSON.stringify(trackerBox)})`);
  await send("导出每周统计");
  await page.waitForFunction(()=>!!window.decide);
  await send("在吗");
  await page.waitForFunction(()=>window.botState().inbox?.[0]?.text==="在吗");
  assert.match(await tracker.innerText(), /等待处理/);
  await page.evaluate(()=>window.decide());
  await history.getByText("我在。",{exact:true}).waitFor();
  assert.equal(await page.evaluate(()=>window.botState().tasks.length),0);
  assert.match(await tracker.innerText(), /待你确认/);
  await history.getByRole("button",{name:"CSV",exact:true}).click();
  await history.getByRole("button",{name:"发送回答"}).click();
  await page.waitForFunction(()=>!!window.releaseWork);
  assert.equal(await box.isEnabled(),true);
  assert.match(await tracker.innerText(), /导出每周统计/);
  await send("查历史会话里的统计");
  await history.getByText("每周统计表",{exact:true}).waitFor();
  assert.doesNotMatch(await history.innerText(), /hidden prompt/);
  assert.equal(await page.evaluate(()=>window.botState().tasks.length),1);
  await page.evaluate(()=>window.releaseWork());
  await page.waitForFunction(()=>window.botState().tasks[0].phase==="done");
  const first = await page.evaluate(()=>window.botState().tasks[0]);
  const prompt = await page.evaluate(t=>window.calls.find(c=>c.cmd==="send_prompt" && c.threadId===t).text,first.id);
  for(const fragment of ["导出每周统计","用哪种格式导出","CSV"]) assert.ok(prompt.includes(fragment), fragment);
  const ref = {kind:"task",id:first.id,title:first.title};
  await page.evaluate(async({id,ref})=>{
    const rt=await import("/src/bots/runtime.ts");
    await rt.send(id,"为何没有创建任务",undefined,crypto.randomUUID(),[],ref);
  },{id,ref});
  assert.equal(await page.evaluate(()=>window.botState().tasks.length),1);
  await send("用反重力cli做，再查一下");
  await page.waitForFunction(()=>window.botState().tasks.length===2 && !!window.terminal);
  const second = await page.evaluate(()=>window.botState().tasks[1]);
  assert.equal(second.menuId,"agy1");
  assert.match(second.dispatchedText,/导出每周统计/);
  assert.notEqual(second.id,first.id);
  assert.equal(second.matter.id,first.matter.id);
  assert.equal(await page.evaluate(()=>window.calls.some(c=>c.cmd==="claim_bot_input")),false);
  // Dot right sidebar opens in Overview list mode (今天 / 活动), showing 1 grouped matter chain with 2 steps.
  assert.equal(await tracker.locator(".bot-track-row").count(),1);
  if (process.env.BOT_SCREENSHOTS) await page.screenshot({path: process.env.BOT_SCREENSHOT_OVERVIEW || "../bot-overview.png"});
  // Clicking the matter row opens the Dot Task Chain Detail view (进度 + 任务已发起 + step nodes).
  await tracker.locator(".bot-track-row").click();
  await tracker.getByText("进度",{exact:true}).waitFor();
  await tracker.getByText("任务已发起",{exact:true}).waitFor();
  if (process.env.BOT_SCREENSHOTS) await page.screenshot({path: process.env.BOT_SCREENSHOT_DETAIL || "../bot-detail.png"});
  // Back / 全部事项 returns cleanly to the Activity list WITHOUT hiding the right sidebar.
  await tracker.getByRole("button",{name:"全部事项"}).click();
  assert.equal(await tracker.locator(".bot-track-row").count(),1);
  // Switching to 记忆 and 自定义 inside the right sidebar keeps chat visible on the left!
  await tracker.getByRole("tab",{name:/记忆/}).click();
  assert.ok(await history.isVisible(), "Chat remains visible when browsing Memory tab");
  await tracker.getByRole("tab",{name:/自定义/}).click();
  assert.ok(await history.isVisible(), "Chat remains visible when browsing Customize tab");
  await tracker.getByRole("tab",{name:/活动/}).click();
  await tracker.locator(".bot-track-row").click();
  await tracker.getByText("进度",{exact:true}).waitFor();
  // Mobile viewport opens the right-docked drawer cleanly with zero horizontal overflow.
  await page.setViewportSize({width:390,height:844});
  await page.locator(".bot-panel").getByRole("button",{name:/事项/}).first().click();
  await tracker.getByText("进度",{exact:true}).waitFor();
  assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));
  if (process.env.BOT_SCREENSHOTS) await page.screenshot({path: process.env.BOT_SCREENSHOT_MOBILE || "../bot-mobile.png"});
  const request = await page.evaluate(async id=>{
    const rt = await import("/src/bots/runtime.ts");
    const key = crypto.randomUUID();
    await rt.send(id,"另开任务检查配色",undefined,key,[],undefined,()=>{});
    return key;
  },id);
  await page.waitForFunction(()=>window.savedTurn);
  await page.reload({waitUntil:"domcontentloaded"});
  await page.evaluate(async () => { window.reloaded = await import("/src/bots/runtime.ts"); });
  await page.waitForFunction(({id,request})=>{
    return window.reloaded.bots().find(b=>b.id===id)?.tasks.find(t=>t.request===request)?.phase==="done";
  },{id,request});
  const recovery = await page.evaluate(async id=>({
    tasks:window.reloaded.bots().find(b=>b.id===id).tasks,
    openBotIds:[...window.reloaded.openBotIds()],
    panel:window.reloaded.panel(),
    calls:window.calls.filter(c=>c.cmd==="send_prompt"),
  }),id);
  assert.deepEqual(recovery.openBotIds,[id],"reload restores previously open Bot automatically");
  assert.equal(recovery.panel,true);
  assert.equal(await page.locator(".bot-panel").count(),1);
  assert.equal(recovery.calls.length,1,"the model prompt is never replayed");
  assert.equal(recovery.calls[0].threadId,request);
  assert.equal(recovery.tasks.length,3);
  assert.equal(new Set(recovery.tasks.map(t=>t.matter.id)).size,2);

  // A long thread reflows while the async selection replaces its DOM nodes.
  await page.setViewportSize({ width: 1500, height: 840 });
  const anchorId = await page.evaluate(async ({id,worker}) => {
    const rt = await import("/src/bots/runtime.ts");
    const { lines, ...body } = structuredClone(rt.bots().find(b => b.id === id));
    const expected = body.revision++;
    if (body.selected === worker) throw Error('expected an older task');
    const append = Array.from({length: 36}, (_,i) => ({
      id: crypto.randomUUID(), role: "assistant", at: Date.now() + i,
      text: "第 " + i + " 轮。" + "这是会随会话列宽变化而自动换行的测试内容，滚动到之前的消息后再查看工作会话。".repeat(3),
      ...(i === 24 ? {task:worker} : {}),
    }));
    await window.nativeBotStore({ kind:"commit", id, body, expected, changes:[], append, wake:false });
    rt.select(id);
    return append[24].id;
  }, {id,worker:first.id});
  const openLink = history.locator(`[data-line-id="${anchorId}"] .bot-link`);
  await openLink.waitFor();
  const getPos = () => openLink.evaluate(b=>{
    const h=b.closest(".bot-history");
    return {offset:b.getBoundingClientRect().top-h.getBoundingClientRect().top, width:h.clientWidth, height:h.clientHeight, top:h.scrollTop, gap:h.scrollHeight-h.scrollTop-h.clientHeight};
  });
  await openLink.evaluate(b=>b.scrollIntoView({block:"center"}));
  await page.waitForFunction(()=>document.querySelector(".bot-scroll-bottom"));
  const before = await getPos();
  const layoutSettled = () => page.evaluate(() => new Promise(done =>
    requestAnimationFrame(() => requestAnimationFrame(() => done()))));
  await openLink.click();
  await page.waitForFunction(async w => (await import("/src/store.ts")).state.currentId === w, first.id);
  await layoutSettled();
  const after = await getPos();
  assert.ok(before.gap > 120 && after.width < before.width && Math.abs(after.offset - before.offset) < 3,
    "reading position changed when opening work " + JSON.stringify({before,after}));
  await page.evaluate(async () => (await import("/src/sessionTabsStore.ts")).openNewSessionInColumn());
  await layoutSettled();
  const back = await getPos();
  assert.ok(back.width === before.width && Math.abs(back.offset - before.offset) < 3,
    "reading position changed when returning " + JSON.stringify({before,back}));
  await page.getByRole("button", {name:"回到底部"}).click();
  await tracker.locator(".bot-track-row").first().click();
  await tracker.getByRole("button", {name:"打开最新工作会话"}).click();
  await page.waitForFunction(async () => !!(await import("/src/store.ts")).state.currentId);
  await layoutSettled();
  assert.ok(Math.abs((await getPos()).gap) < 2, "following the latest message should survive opening a tab");

  // Already in split mode: opening a different task (which commits bot.selected) must keep keyed DOM nodes
  // and never shift Bot's own scrollbar, whether scrolled up or pinned at the bottom.
  const latestTaskId = await page.evaluate(async () => (await import("/src/store.ts")).state.currentId);
  assert.notEqual(latestTaskId, first.id);
  await openLink.evaluate(b => b.scrollIntoView({ block: "center" }));
  await layoutSettled();
  const beforeSplitScrolled = await getPos();
  await openLink.evaluate(b => { window.__botOpenBtnRef = b; });
  await openLink.click();
  await page.waitForFunction(async w => (await import("/src/store.ts")).state.currentId === w, first.id);
  await layoutSettled();
  const afterSplitScrolled = await getPos();
  const preservedBtn = await openLink.evaluate(b => b === window.__botOpenBtnRef);
  assert.equal(preservedBtn, true, "selecting another task must not tear down message row DOM nodes");
  assert.ok(
    Math.abs(afterSplitScrolled.top - beforeSplitScrolled.top) <= 1 && Math.abs(afterSplitScrolled.offset - beforeSplitScrolled.offset) <= 1,
    "split-mode work switch shifted scrolled Bot history " + JSON.stringify({ beforeSplitScrolled, afterSplitScrolled }),
  );
  await page.getByRole("button", { name: "回到底部" }).click();
  await layoutSettled();
  const beforeSplitBottom = await getPos();
  await tracker.getByRole("button", { name: "打开最新工作会话" }).click();
  await page.waitForFunction(async w => (await import("/src/store.ts")).state.currentId === w, latestTaskId);
  await layoutSettled();
  const afterSplitBottom = await getPos();
  assert.ok(
    Math.abs(afterSplitBottom.gap) < 2 && Math.abs(afterSplitBottom.top - beforeSplitBottom.top) <= 1,
    "split-mode work switch at bottom shifted Bot history " + JSON.stringify({ beforeSplitBottom, afterSplitBottom }),
  );

  // Full-stage at bottom: switching bot.selected while opening another task must never clamp scrollTop to 0
  // or trigger older() pagination.
  await page.evaluate(async () => (await import("/src/sessionTabsStore.ts")).openNewSessionInColumn());
  await layoutSettled();
  const rowsBeforeFullSelect = await history.locator("[data-line-id]").count();
  await tracker.getByRole("button", { name: "全部事项" }).click();
  await tracker.locator(".bot-track-row").nth(1).click();
  await tracker.locator(".bot-open-work").first().click();
  await page.waitForFunction(async w => (await import("/src/store.ts")).state.currentId === w, first.id);
  await layoutSettled();
  const afterFullSelect = await getPos();
  const rowsAfterFullSelect = await history.locator("[data-line-id]").count();
  assert.ok(Math.abs(afterFullSelect.gap) < 2, "full-stage bottom open shifted off bottom " + JSON.stringify(afterFullSelect));
  assert.equal(rowsAfterFullSelect, rowsBeforeFullSelect, "opening a different task must not falsely trigger older() history pagination");

  await page.evaluate(async () => (await import("/src/sessionTabsStore.ts")).openNewSessionInColumn());
  console.log("PASS work tab opens on the clicked line, round trips and preserves bottom following");

  // Small upward scroll (<48px from bottom) must immediately detach bottom-stick so async inner growth
  // does not yank the user back to bottom; downward wheel back to bottom smoothly re-engages without jitter.
  await layoutSettled();
  const botBox = await history.boundingBox();
  await page.mouse.move(botBox.x + botBox.width / 2, botBox.y + botBox.height / 2);
  await page.mouse.wheel(0, -24);
  await layoutSettled();
  const afterSmallUp = await history.evaluate(h => ({ top: h.scrollTop, gap: h.scrollHeight - h.scrollTop - h.clientHeight }));
  assert.ok(afterSmallUp.gap >= 15 && afterSmallUp.gap < 48, `Expected small upward gap < 48px, got ${JSON.stringify(afterSmallUp)}`);
  await history.evaluate(h => {
    const spacer = document.createElement("div");
    spacer.id = "bot-scroll-growth-probe";
    spacer.style.height = "20px";
    h.querySelector(".bot-history-inner").appendChild(spacer);
  });
  await layoutSettled();
  const afterInnerGrowth = await history.evaluate(h => {
    const top = h.scrollTop;
    h.querySelector("#bot-scroll-growth-probe")?.remove();
    return top;
  });
  assert.ok(Math.abs(afterInnerGrowth - afterSmallUp.top) <= 1,
    `Small upward scroll in Bot chat was yanked back to bottom on resize: ${afterSmallUp.top} -> ${afterInnerGrowth}`);
  await page.mouse.wheel(0, 120);
  await layoutSettled();
  assert.ok(Math.abs((await getPos()).gap) < 2, "scrolling back down to bottom should land cleanly at bottom");
  console.log("PASS Bot chat small upward scroll detaches bottom-stick and downward wheel lands cleanly");

  // Direct Bot switching: clicking/selecting a different Bot replaces the open pane instead of multi-opening.
  const switchCheck = await page.evaluate(async (firstId) => {
    const rt = await import("/src/bots/runtime.ts");
    const tick = () => new Promise(r => setTimeout(r, 20));
    await rt.createBot("二号机", await rt.prepareBotCreate());
    await tick();
    const secondId = rt.botId();
    const afterCreate = [...rt.openBotIds()];
    rt.select(firstId);
    await tick();
    const afterSwitchBack = [...rt.openBotIds()];
    rt.select(secondId);
    await tick();
    const afterSwitchSecond = [...rt.openBotIds()];
    return { firstId, secondId, afterCreate, afterSwitchBack, afterSwitchSecond };
  }, id);
  assert.notEqual(switchCheck.secondId, switchCheck.firstId);
  assert.deepEqual(switchCheck.afterCreate, [switchCheck.secondId]);
  assert.deepEqual(switchCheck.afterSwitchBack, [switchCheck.firstId]);
  assert.deepEqual(switchCheck.afterSwitchSecond, [switchCheck.secondId]);
  assert.equal(await page.locator(".bot-panel").count(), 1, "switching Bots must keep 1 Bot pane instead of multi-opening");

  // Auto-stop prior running work session in the same matter on follow-up executor switch.
  const cancelCheck = await page.evaluate(async (firstId) => {
    const rt = await import("/src/bots/runtime.ts");
    rt.select(firstId);
    await new Promise(r => setTimeout(r, 80));
    const current = structuredClone(rt.bots().find(x => x.id === firstId));
    const activeTaskId = crypto.randomUUID();
    const activeMatterId = activeTaskId;
    const { lines: _ignored, ...body } = current;
    body.tasks.push({
      id: activeTaskId,
      title: "排查 MCP 工具缺失",
      stepTitle: "排查 MCP 工具缺失",
      phase: "running",
      target: { agentKind: "lyra", model: "test/worker" },
      request: activeTaskId,
      after: 0,
      started: Date.now(),
      linked: true,
      matter: { id: activeMatterId, title: "排查 MCP 工具缺失" },
      project: "/project",
    });
    body.selected = activeTaskId;
    const expected = current.revision;
    body.revision = expected + 1;
    await window.nativeBotStore({
      kind: "commit",
      id: firstId,
      expected,
      body,
      changes: [],
      append: [{ id: activeTaskId, role: "user", text: "查查nova为何看不到vega的mcp的另外5个工具", ts: Date.now(), topicTask: activeTaskId }],
      wake: true,
    });
    rt.select(firstId);
    await new Promise(r => setTimeout(r, 150));
    const followId = crypto.randomUUID();
    await rt.send(firstId, "用反重力cli查", undefined, followId, [], { kind: "task", id: activeTaskId, title: "排查 MCP 工具缺失", phase: "running" });
    await new Promise(r => setTimeout(r, 250));
    const botAfter = rt.bots().find(x => x.id === firstId);
    const prior = botAfter.tasks.find(t => t.id === activeTaskId);
    const next = botAfter.tasks.find(t => t.id === followId);
    const cancelled = window.calls.filter(c => c.cmd === "cancel_turn" && c.threadId === activeTaskId);
    return { priorPhase: prior?.phase, nextMenuId: next?.menuId, nextMatterId: next?.matter?.id, activeMatterId, cancelledCount: cancelled.length };
  }, id);
  assert.equal(cancelCheck.priorPhase, "cancelled", "prior running task in same matter should be marked cancelled on follow-up");
  assert.equal(cancelCheck.nextMenuId, "agy1", "follow-up should launch Antigravity CLI");
  assert.equal(cancelCheck.nextMatterId, cancelCheck.activeMatterId, "follow-up should stay in the same matter");
  assert.ok(cancelCheck.cancelledCount >= 1, "cancel_turn must be invoked to stop the superseded running session");

  // Manual cancel in work session immediately updates Bot matter and removes the cancelled task from
  // subsequent brain prompts (active matters digest & selected focus), delivering only a one-time notice.
  const manualStopCheck = await page.evaluate(async (secondId) => {
    const rt = await import("/src/bots/runtime.ts");
    const api = window.__TAURI_INTERNALS__, base = api.invoke;
    const brains = new Map();
    const brainPrompts = [];
    api.invoke = async (cmd, a = {}) => {
      if (cmd === "create_thread" && a.botBrain) {
        const t = await base(cmd, a);
        brains.set(t.id, t);
        return structuredClone(t);
      }
      if (cmd === "get_thread" && brains.has(a.threadId)) return structuredClone(brains.get(a.threadId));
      if (cmd === "send_prompt" && brains.has(a.threadId)) {
        const t = brains.get(a.threadId);
        const input = a.text.split("【用户消息】\n").at(-1);
        const push = item => t.items.push({ id: t.items.length + 1, ...item });
        push({ type: "user", text: a.text });
        brainPrompts.push(a.text);
        if (input === "持续运行一个不对的任务") {
          push({ type: "tool", kind: "bot_dispatch", status: "completed", rawInput: { action: "start", title: "错误打开的任务", step_title: "执行错误任务", reply: "已派发。" } });
          push({ type: "turn", stopReason: "bot_handoff" });
        } else {
          push({ type: "assistant", text: "好的，我们聊新的。" });
          push({ type: "turn", stopReason: "end_turn" });
        }
        return;
      }
      return base(cmd, a);
    };
    try {
      rt.select(secondId);
      await new Promise(r => setTimeout(r, 80));
      const rev = rt.bots().find(b => b.id === secondId).revision;
      await rt.saveBot({
        name: "二号机",
        remember: false,
        profile: { cwd: "/synthetic", freshScratch: false, roam: null, quote: "", agentKind: "lyra", model: "test/worker", mode: "build", reasoningEffort: "" },
      }, secondId, rev);
      const reqWrong = crypto.randomUUID();
      await rt.send(secondId, "持续运行一个不对的任务", undefined, reqWrong);
      await new Promise(r => setTimeout(r, 120));
      const phaseBeforeCancel = rt.bots().find(b => b.id === secondId)?.tasks.find(t => t.id === reqWrong)?.phase;
      // User manually cancels the running work session directly
      await api.invoke("cancel_turn", { threadId: reqWrong });
      // User immediately sends an unrelated message to the Bot
      await rt.send(secondId, "换个话题聊聊", undefined, crypto.randomUUID());
      const afterFirst = rt.bots().find(b => b.id === secondId);
      const phaseAfterCancel = afterFirst?.tasks.find(t => t.id === reqWrong)?.phase;
      const selectedAfterCancel = afterFirst?.selected;
      const firstBrainPrompt = brainPrompts.at(-1) || "";
      // User sends another unrelated message
      await rt.send(secondId, "再聊一句", undefined, crypto.randomUUID());
      const secondBrainPrompt = brainPrompts.at(-1) || "";
      return { phaseBeforeCancel, phaseAfterCancel, selectedAfterCancel, firstBrainPrompt, secondBrainPrompt };
    } finally {
      api.invoke = base;
    }
  }, switchCheck.secondId);
  assert.ok(["starting", "running"].includes(manualStopCheck.phaseBeforeCancel), `expected active before cancel, got ${manualStopCheck.phaseBeforeCancel}`);
  assert.equal(manualStopCheck.phaseAfterCancel, "cancelled", "manual cancel must immediately update Bot task to cancelled before next brain turn");
  assert.equal(manualStopCheck.selectedAfterCancel, undefined, "manual cancel must clear sticky selected task");
  assert.doesNotMatch(manualStopCheck.firstBrainPrompt, /【当前事项列表/, "cancelled task must not be listed in active matters digest");
  assert.doesNotMatch(manualStopCheck.firstBrainPrompt, /【用户最近讨论的工作/, "cancelled task must not stay sticky as recent work focus");
  assert.match(manualStopCheck.firstBrainPrompt, /【任务状态变更（重要）】[\s\S]*错误打开的任务/, "existing brain receives one-time notice that the task was stopped");
  assert.doesNotMatch(manualStopCheck.secondBrainPrompt, /错误打开的任务/, "subsequent turns must completely forget the manually stopped wrong task");

  // Wait-step support: "先做A -> 等A完成了做B -> 等B完成了做C", plus failure cascade & UI cancel-wait.
  await page.setViewportSize({ width: 1400, height: 860 });
  const waitFlow = await page.evaluate(async () => {
    const rt = await import("/src/bots/runtime.ts");
    const api = window.__TAURI_INTERNALS__, base = api.invoke;
    const brains = new Map();
    const heldWork = new Map();
    const dispatchedPrompts = new Map();
    const completeWork = (threadId, answer) => {
      const entry = heldWork.get(threadId);
      if (!entry) return;
      entry.running = false;
      entry.report = { id: 2, reason: "end_turn", answer };
    };
    const thirdId = await rt.prepareBotCreate();
    await rt.createBot("等待测试机", thirdId);
    const initRev = rt.bots().find(b => b.id === thirdId).revision;
    await rt.saveBot({
      name: "等待测试机",
      remember: false,
      profile: { cwd: "/synthetic", freshScratch: false, roam: null, quote: "", agentKind: "lyra", model: "test/worker", mode: "build", reasoningEffort: "" },
    }, thirdId, initRev);
    api.invoke = async (cmd, a = {}) => {
      if (cmd === "create_thread" && a.botBrain) {
        const t = await base(cmd, a);
        brains.set(t.id, t);
        return structuredClone(t);
      }
      if (cmd === "get_thread" && brains.has(a.threadId)) return structuredClone(brains.get(a.threadId));
      if (cmd === "create_thread" && a.botLink) {
        heldWork.set(a.botLink.requestId, { running: true, report: null });
        return base(cmd, a);
      }
      if (cmd === "send_prompt" && brains.has(a.threadId)) {
        const t = brains.get(a.threadId);
        const input = a.text.split("【用户消息】\n").at(-1);
        const push = item => t.items.push({ id: t.items.length + 1, ...item });
        push({ type: "user", text: a.text });
        const botNow = rt.bots().find(b => b.id === thirdId);
        const lastTask = botNow?.tasks.at(-1);
        if (input === "帮我先做步骤A") {
          push({ type: "tool", kind: "bot_dispatch", status: "completed", rawInput: { action: "start", title: "联调步骤A", step_title: "执行步骤A", executor_hint: "test/worker", reply: "已开始步骤A。" } });
          push({ type: "turn", stopReason: "bot_handoff" });
        } else if (input === "等A完成了做B") {
          push({ type: "tool", kind: "bot_dispatch", status: "completed", rawInput: {
            action: "continue",
            matter_id: lastTask?.matter?.id || lastTask?.id,
            step_title: "执行步骤B",
            wait_for: [lastTask?.matter?.id || lastTask?.id],
            executor_hint: "test/worker",
            prompt: "基于步骤A的结果执行步骤B",
            reply: "好的，等步骤A完成后自动做步骤B。",
          } });
          push({ type: "turn", stopReason: "bot_handoff" });
        } else if (input === "等B完成了做C") {
          push({ type: "tool", kind: "bot_dispatch", status: "completed", rawInput: {
            action: "continue",
            matter_id: lastTask?.matter?.id || lastTask?.id,
            step_title: "执行步骤C",
            wait_for: [lastTask?.id],
            executor_hint: "test/worker",
            prompt: "基于步骤B的结果执行步骤C",
            reply: "好的，等步骤B完成后自动做步骤C。",
          } });
          push({ type: "turn", stopReason: "bot_handoff" });
        } else if (input === "启动任务D") {
          push({ type: "tool", kind: "bot_dispatch", status: "completed", rawInput: { action: "start", title: "任务D", step_title: "任务D", executor_hint: "test/worker" } });
          push({ type: "turn", stopReason: "bot_handoff" });
        } else if (input === "等任务D完成了做E") {
          push({ type: "tool", kind: "bot_dispatch", status: "completed", rawInput: {
            action: "start",
            title: "任务E",
            step_title: "任务E",
            wait_for: [lastTask?.id],
            executor_hint: "test/worker",
            prompt: "执行任务E",
          } });
          push({ type: "turn", stopReason: "bot_handoff" });
        } else {
          push({ type: "assistant", text: "收到。" });
          push({ type: "turn", stopReason: "end_turn" });
        }
        return;
      }
      if (cmd === "send_prompt" && heldWork.has(a.threadId)) {
        dispatchedPrompts.set(a.threadId, a.text);
        return base(cmd, a);
      }
      if (cmd === "bot_work_status" && heldWork.has(a.threadId)) {
        const st = heldWork.get(a.threadId);
        return { running: st.running, cursor: st.report ? 2 : 0, target: { agentKind: "lyra", model: "test/worker" }, confirmed: "test/worker", report: st.report };
      }
      return base(cmd, a);
    };
    const waitUntil = async (fn, label = "", timeout = 5000) => {
      const start = Date.now();
      while (Date.now() - start < timeout) {
        if (fn()) return;
        await new Promise(r => setTimeout(r, 40));
      }
      const snap = rt.bots().find(b => b.id === thirdId);
      throw new Error(`waitUntil timeout (${label}): ` + JSON.stringify({
        pending: snap?.pending,
        tasks: snap?.tasks.map(t => ({ id: t.id, title: t.title, phase: t.phase, dependsOn: t.dependsOn })),
        lastLines: snap?.lines.slice(-4).map(l => ({ role: l.role, text: l.text })),
      }));
    };
    try {
      rt.select(thirdId);
      const reqA = crypto.randomUUID();
      await rt.send(thirdId, "帮我先做步骤A", undefined, reqA);
      await waitUntil(() => rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqA)?.phase === "running", "A running");

      const reqB = crypto.randomUUID();
      await rt.send(thirdId, "等A完成了做B", undefined, reqB);
      await waitUntil(() => rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqB)?.phase === "queued");

      const reqC = crypto.randomUUID();
      await rt.send(thirdId, "等B完成了做C", undefined, reqC);
      await waitUntil(() => rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqC)?.phase === "queued");

      const beforeFinishA = {
        aPhase: rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqA)?.phase,
        bPhase: rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqB)?.phase,
        cPhase: rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqC)?.phase,
        bPromptExists: dispatchedPrompts.has(reqB),
        cPromptExists: dispatchedPrompts.has(reqC),
      };

      // Finish A -> B wakes up automatically with A's output, while C stays queued waiting on B!
      completeWork(reqA, "结果：A已完成并产出关键指标42\n验证：已核实");
      await waitUntil(() => rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqB)?.phase === "running");
      const whileBRunning = {
        aPhase: rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqA)?.phase,
        bPhase: rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqB)?.phase,
        cPhase: rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqC)?.phase,
        bPrompt: dispatchedPrompts.get(reqB) || "",
      };

      // Finish B -> C wakes up automatically with B's output!
      completeWork(reqB, "结果：B已处理指标42\n验证：已核实");
      await waitUntil(() => rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqC)?.phase === "running");
      const whileCRunning = {
        bPhase: rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqB)?.phase,
        cPhase: rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqC)?.phase,
        cPrompt: dispatchedPrompts.get(reqC) || "",
      };
      completeWork(reqC, "结果：C已完成\n验证：已核实");
      await waitUntil(() => rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqC)?.phase === "done");

      // Failure/cancel guard: if D fails, waiting task E is automatically cancelled and never launches!
      const reqD = crypto.randomUUID();
      await rt.send(thirdId, "启动任务D", undefined, reqD);
      await waitUntil(() => rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqD)?.phase === "running");
      const reqE = crypto.randomUUID();
      await rt.send(thirdId, "等任务D完成了做E", undefined, reqE);
      await waitUntil(() => rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqE)?.phase === "queued");
      const dEntry = heldWork.get(reqD);
      dEntry.running = false;
      dEntry.report = { id: 2, reason: "cancelled", answer: "" };
      await waitUntil(() => rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqE)?.phase === "cancelled");
      const blockedE = {
        dPhase: rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqD)?.phase,
        ePhase: rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqE)?.phase,
        eLaunched: dispatchedPrompts.has(reqE),
      };

      // User can also click "取消等待" directly without stopping prerequisite.
      const reqG = crypto.randomUUID();
      await rt.send(thirdId, "启动任务D", undefined, reqG);
      await waitUntil(() => rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqG)?.phase === "running");
      const reqH = crypto.randomUUID();
      await rt.send(thirdId, "等任务D完成了做E", undefined, reqH);
      await waitUntil(() => rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqH)?.phase === "queued");
      await rt.cancelQueuedTask(thirdId, reqH);
      const afterManualCancelWait = {
        gPhase: rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqG)?.phase,
        hPhase: rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqH)?.phase,
        hLaunched: dispatchedPrompts.has(reqH),
      };
      completeWork(reqG, "结果：G已完成\n验证：已核实");
      await waitUntil(() => rt.bots().find(b => b.id === thirdId)?.tasks.find(t => t.id === reqG)?.phase === "done");

      return { thirdId, beforeFinishA, whileBRunning, whileCRunning, blockedE, afterManualCancelWait };
    } finally {
      api.invoke = base;
    }
  });

  assert.equal(waitFlow.beforeFinishA.aPhase, "running", "A must keep running when B waits on A");
  assert.equal(waitFlow.beforeFinishA.bPhase, "queued", "B must wait in queued phase");
  assert.equal(waitFlow.beforeFinishA.cPhase, "queued", "C must wait in queued phase");
  assert.equal(waitFlow.beforeFinishA.bPromptExists, false, "B must not launch before A finishes");
  assert.equal(waitFlow.beforeFinishA.cPromptExists, false, "C must not launch before B finishes");
  assert.equal(waitFlow.whileBRunning.aPhase, "done");
  assert.equal(waitFlow.whileBRunning.bPhase, "running");
  assert.equal(waitFlow.whileBRunning.cPhase, "queued", "C stays queued while B is still running");
  assert.match(waitFlow.whileBRunning.bPrompt, /关键指标42/, "B receives A's completed output");
  assert.equal(waitFlow.whileCRunning.bPhase, "done");
  assert.equal(waitFlow.whileCRunning.cPhase, "running");
  assert.match(waitFlow.whileCRunning.cPrompt, /处理指标42/, "C receives B's completed output");
  assert.equal(waitFlow.blockedE.dPhase, "cancelled");
  assert.equal(waitFlow.blockedE.ePhase, "cancelled", "cancelled prerequisite must cancel waiting step");
  assert.equal(waitFlow.blockedE.eLaunched, false, "waiting step must never launch when prerequisite fails/cancels");
  assert.equal(waitFlow.afterManualCancelWait.gPhase, "running", "cancelling queued wait must not stop running prerequisite");
  assert.equal(waitFlow.afterManualCancelWait.hPhase, "cancelled");
  assert.equal(waitFlow.afterManualCancelWait.hLaunched, false);

  // Layout regression test: wide Markdown tables with Windows file:/// links inside narrow split Bot pane
  // (matching ~700px total panel width -> ~360px chat column) must stay strictly inside the bubble without
  // horizontal chat overflow or 1-char vertical column collapse.
  await page.setViewportSize({ width: 760, height: 820 });
  const layoutCheck = await page.evaluate(async (secondId) => {
    const rt = await import("/src/bots/runtime.ts");
    rt.select(secondId);
    await new Promise(r => setTimeout(r, 80));
    const current = structuredClone(rt.bots().find(x => x.id === secondId));
    const { lines: _ignored, ...body } = current;
    const expected = current.revision;
    body.revision = expected + 1;
    const msgId = crypto.randomUUID();
    const askId = crypto.randomUUID();
    const md = [
      "以下为本机 nova 与 vega 相关目录统计：",
      "",
      "| 目录路径 | 项目类型 | 文件数 | 说明与状态 |",
      "| --- | --- | --- | --- |",
      "| [D:\\code\\nova-client-jev-ab-92a5740](file:///D:/code/nova-client-jev-ab-92a5740) | nova | 1248 | 这是用于联调验证和排查样式问题的工作目录副本 |",
      "| [D:\\code\\nova-client-lyra-removal-review](file:///D:/code/nova-client-lyra-removal-review) | nova | 986 | 长期保留用于对比历史提交与重构差异 |",
    ].join("\n");
    const askForm = {
      title: "git 查询改用 dsv4.1f 1214",
      submitLabel: "发送回答",
      fields: [{
        id: "answer",
        label: "你的回答",
        kind: "radio",
        required: true,
        defaultValue: "",
        options: [
          { label: "只是记住这条偏好，暂时不重跑", value: "只是记住这条偏好，暂时不重跑" },
          { label: "现在用它重跑 vega 与 nova 未提交统计", value: "现在用它重跑 vega 与 nova 未提交统计" },
          { label: "以后凡是 git 查询都默认用它，且先给我确认再执行", value: "以后凡是 git 查询都默认用它，且先给我确认再执行" },
        ],
      }],
    };
    await window.nativeBotStore({
      kind: "commit",
      id: secondId,
      expected,
      body,
      changes: [],
      append: [
        { id: msgId, role: "assistant", text: md, at: Date.now() },
        { id: askId, role: "assistant", text: "要怎么处理这个偏好变更？", askForm, at: Date.now() + 1 },
      ],
      wake: false,
    });
    rt.select(secondId);
    await new Promise(r => setTimeout(r, 200));
    const hist = document.querySelector(".bot-history");
    const row = document.querySelector(`[data-line-id="${msgId}"]`);
    const bubble = row?.querySelector(".bot-assistant");
    const actions = row?.querySelector(".bot-msg-actions");
    const tableWrap = bubble?.querySelector(".md-table-wrap");
    const table = bubble?.querySelector("table");
    const firstBodyRow = table?.querySelector("tbody tr");
    const fileBtn = table?.querySelector("button.md-file-ref");
    const askRow = document.querySelector(`[data-line-id="${askId}"]`);
    const askCard = askRow?.querySelector(".bot-ask-form");
    const askChips = Array.from(askCard?.querySelectorAll(".bot-ask-chip") ?? []);
    const askCardRect = askCard?.getBoundingClientRect();
    const askChipOverflows = askChips.some(chip => {
      const r = chip.getBoundingClientRect();
      return !askCardRect || r.right > askCardRect.right - 1;
    });
    const askChipBorder = askChips[0] ? getComputedStyle(askChips[0]).borderTopStyle : "";
    return {
      histScrollWidth: hist?.scrollWidth ?? 0,
      histClientWidth: hist?.clientWidth ?? 0,
      bubbleRight: bubble?.getBoundingClientRect().right ?? 0,
      tableRight: tableWrap?.getBoundingClientRect().right ?? 0,
      tableScrollWidth: tableWrap?.scrollWidth ?? 0,
      tableClientWidth: tableWrap?.clientWidth ?? 0,
      bubbleBottom: bubble?.getBoundingClientRect().bottom ?? 0,
      actionsTop: actions?.getBoundingClientRect().top ?? 0,
      actionsRight: actions?.getBoundingClientRect().right ?? 0,
      historyRight: hist?.getBoundingClientRect().right ?? 0,
      rowHeight: firstBodyRow?.getBoundingClientRect().height ?? 0,
      fileBtnWidth: fileBtn?.getBoundingClientRect().width ?? 0,
      fileBtnHeight: fileBtn?.getBoundingClientRect().height ?? 0,
      askChipCount: askChips.length,
      askChipOverflows,
      askChipBorder,
    };
  }, switchCheck.secondId);
  assert.ok(
    layoutCheck.histScrollWidth <= layoutCheck.histClientWidth + 1,
    `bot-history must never overflow horizontally: ${JSON.stringify(layoutCheck)}`,
  );
  assert.ok(
    layoutCheck.tableRight <= layoutCheck.bubbleRight + 1,
    `markdown table must stay inside assistant bubble: ${JSON.stringify(layoutCheck)}`,
  );
  assert.ok(
    layoutCheck.tableScrollWidth > layoutCheck.tableClientWidth,
    `wide table inside narrow bubble should scroll horizontally inside itself: ${JSON.stringify(layoutCheck)}`,
  );
  assert.ok(
    layoutCheck.actionsTop >= layoutCheck.bubbleBottom - 1 && layoutCheck.actionsRight <= layoutCheck.historyRight + 1,
    `narrow pane actions must fit below the assistant bubble: ${JSON.stringify(layoutCheck)}`,
  );
  assert.ok(
    layoutCheck.rowHeight > 20 && layoutCheck.rowHeight < 70,
    `table row must remain compact (2 lines max, no vertical tower): ${JSON.stringify(layoutCheck)}`,
  );
  assert.ok(
    layoutCheck.fileBtnWidth > 0 && layoutCheck.fileBtnWidth <= 190 && layoutCheck.fileBtnHeight < 36,
    `md-file-ref inside table cell must render as compact bounded chip: ${JSON.stringify(layoutCheck)}`,
  );
  assert.ok(
    layoutCheck.askChipCount >= 4 && !layoutCheck.askChipOverflows && layoutCheck.askChipBorder === "solid",
    `ask form chips must wrap inside the card with solid pill borders: ${JSON.stringify(layoutCheck)}`,
  );
  if (process.env.BOT_LAYOUT_SCREENSHOT) {
    await page.locator(".bot-panel").screenshot({ path: process.env.BOT_LAYOUT_SCREENSHOT });
  }

  // Sidebar matters list: time labels, descending order by latest activity within each date bucket,
  // live reordering on new activity, title truncation without overlap, and persistence across reload.
  await page.setViewportSize({ width: 1400, height: 860 });
  const sidebarOrderCheck = await page.evaluate(async () => {
    const rt = await import("/src/bots/runtime.ts");
    const botId = await rt.prepareBotCreate();
    await rt.createBot("时间排序测试机", botId);
    const now = new Date();
    const atLocal = (daysAgo, hour, minute) => {
      const d = new Date(now.getFullYear(), now.getMonth(), now.getDate() - daysAgo, hour, minute, 0, 0);
      return d.getTime();
    };
    const tTodayEarly = atLocal(0, 8, 15);
    const tTodayMid = atLocal(0, 9, 40);
    const tTodayLate = atLocal(0, 10, 5);
    const tYesterdayEarly = atLocal(1, 9, 10);
    const tYesterdayLate = atLocal(1, 18, 25);
    const tEarlierOld = atLocal(4, 11, 20);
    const tEarlierNew = atLocal(3, 15, 45);
    const mkTask = (id, title, phase, started, extra = {}) => ({
      id,
      request: id,
      title,
      stepTitle: title,
      phase,
      target: { agentKind: "lyra", model: "test/worker" },
      after: 0,
      started,
      linked: false,
      matter: { id, title },
      ...extra,
    });
    const commitTasks = async (tasks) => {
      const current = structuredClone(rt.bots().find(x => x.id === botId));
      const { lines: _ignored, ...body } = current;
      const expected = current.revision;
      body.tasks = tasks;
      body.revision = expected + 1;
      await window.nativeBotStore({
        kind: "commit",
        id: botId,
        expected,
        body,
        changes: [],
        append: [],
        wake: false,
      });
      await rt.loadLocalHistory(botId).catch(() => {});
      // Trigger store read so local signal catches up immediately.
      rt.select(botId);
      await new Promise(r => setTimeout(r, 120));
    };
    const longTitle = "超长标题用于验证侧栏事项时间显示时不会挤压换行或者与右侧时间标签发生任何重叠";
    const initialTasks = [
      mkTask("m-today-early", longTitle, "done", tTodayEarly, { completedAt: tTodayEarly }),
      mkTask("m-today-late", "今天最新中断事项", "interrupted", tTodayEarly, { completedAt: tTodayLate }),
      mkTask("m-today-mid", "今天中间完成事项", "done", tTodayMid, { completedAt: tTodayMid }),
      mkTask("m-yest-early", "昨天较早事项", "done", tYesterdayEarly, { completedAt: tYesterdayEarly }),
      mkTask("m-yest-late", "昨天较晚事项", "done", tYesterdayLate, { completedAt: tYesterdayLate }),
      mkTask("m-earlier-old", "更早旧事项", "done", tEarlierOld, { completedAt: tEarlierOld }),
      mkTask("m-earlier-new", "更早新事项", "done", tEarlierNew, { completedAt: tEarlierNew }),
    ];
    await commitTasks(initialTasks);
    // Force full reload of bot from hostStore to reflect committed revision.
    rt.closeBotPane(botId);
    rt.select(botId);
    await new Promise(r => setTimeout(r, 180));

    const snapshotDom = () => {
      const groups = Array.from(document.querySelectorAll(".bot-tracker .bot-date-group")).map(g => {
        const heading = g.querySelector(".bot-date-heading")?.textContent?.trim() ?? "";
        const rows = Array.from(g.querySelectorAll(".bot-matter-row")).map(row => {
          const titleEl = row.querySelector(".bot-matter-title");
          const timeEl = row.querySelector(".bot-matter-time");
          const rowRect = row.getBoundingClientRect();
          const titleRect = titleEl?.getBoundingClientRect();
          const timeRect = timeEl?.getBoundingClientRect();
          return {
            id: row.getAttribute("data-matter-id") || "",
            title: titleEl?.textContent?.trim() || "",
            time: timeEl?.textContent?.trim() || "",
            timeTitle: timeEl?.getAttribute("title") || "",
            overlap: !!(titleRect && timeRect && titleRect.right > timeRect.left + 1),
            timeOutOfBounds: !!(timeRect && timeRect.right > rowRect.right + 1),
            timeMultiline: !!(timeRect && timeRect.height > 26),
          };
        });
        return { heading, rows };
      });
      return groups;
    };

    const beforeUpdate = snapshotDom();

    // Update the bottom item in "今天" with newer activity -> must move to the very top of "今天".
    const bumpedToday = atLocal(0, 11, 55);
    const nextTasks = initialTasks.map(t => t.id === "m-today-early"
      ? { ...t, updatedAt: bumpedToday, updates: [{ at: bumpedToday, stage: "done", text: "补充了新进展" }] }
      : t);
    await commitTasks(nextTasks);
    rt.closeBotPane(botId);
    rt.select(botId);
    await new Promise(r => setTimeout(r, 180));
    const afterSameGroupBump = snapshotDom();

    // Update an item from "昨天" with an activity today -> must move into "今天" at the top.
    const bumpedYesterday = atLocal(0, 12, 30);
    const promotedTasks = nextTasks.map(t => t.id === "m-yest-early"
      ? { ...t, updatedAt: bumpedYesterday, updates: [{ at: bumpedYesterday, stage: "running", text: "今天恢复执行" }] }
      : t);
    await commitTasks(promotedTasks);
    rt.closeBotPane(botId);
    rt.select(botId);
    await new Promise(r => setTimeout(r, 180));
    const afterCrossGroupBump = snapshotDom();

    return { botId, beforeUpdate, afterSameGroupBump, afterCrossGroupBump };
  });

  assert.deepEqual(sidebarOrderCheck.beforeUpdate.map(g => g.heading), ["今天", "昨天", "更早"]);
  assert.deepEqual(
    sidebarOrderCheck.beforeUpdate[0].rows.map(r => [r.id, r.time]),
    [
      ["m-today-late", "10:05"],
      ["m-today-mid", "09:40"],
      ["m-today-early", "08:15"],
    ],
    "今天 group must be ordered descending by latest activity time and show HH:mm",
  );
  assert.deepEqual(
    sidebarOrderCheck.beforeUpdate[1].rows.map(r => [r.id, r.time]),
    [
      ["m-yest-late", "昨天 18:25"],
      ["m-yest-early", "昨天 09:10"],
    ],
    "昨天 group must be ordered descending and show 昨天 HH:mm",
  );
  assert.deepEqual(
    sidebarOrderCheck.beforeUpdate[2].rows.map(r => r.id),
    ["m-earlier-new", "m-earlier-old"],
    "更早 group must be ordered descending by latest activity time",
  );
  for (const g of sidebarOrderCheck.beforeUpdate) {
    for (const r of g.rows) {
      assert.ok(r.time.length > 0 && r.timeTitle.length > 0, `every matter row must render visible time and tooltip: ${JSON.stringify(r)}`);
      assert.equal(r.overlap, false, `title must truncate cleanly without overlapping time: ${JSON.stringify(r)}`);
      assert.equal(r.timeOutOfBounds, false, `time must stay inside matter row bounds: ${JSON.stringify(r)}`);
      assert.equal(r.timeMultiline, false, `time must stay single-line: ${JSON.stringify(r)}`);
    }
  }
  assert.deepEqual(
    sidebarOrderCheck.afterSameGroupBump[0].rows.map(r => [r.id, r.time]),
    [
      ["m-today-early", "11:55"],
      ["m-today-late", "10:05"],
      ["m-today-mid", "09:40"],
    ],
    "updating an older item in 今天 must move it to the top of 今天 with updated time",
  );
  assert.deepEqual(
    sidebarOrderCheck.afterCrossGroupBump[0].rows.map(r => [r.id, r.time]),
    [
      ["m-yest-early", "12:30"],
      ["m-today-early", "11:55"],
      ["m-today-late", "10:05"],
      ["m-today-mid", "09:40"],
    ],
    "updating an item from 昨天 with today activity must move it to the top of 今天",
  );
  assert.deepEqual(
    sidebarOrderCheck.afterCrossGroupBump[1].rows.map(r => [r.id, r.time]),
    [["m-yest-late", "昨天 18:25"]],
  );

  // Reload page and confirm time labels, buckets, and ordering stay identical.
  await page.reload({ waitUntil: "domcontentloaded" });
  await page.locator(`.bot-panel[data-bot-pane="${sidebarOrderCheck.botId}"] .bot-matter-row`).first().waitFor();
  const afterReload = await page.evaluate(() =>
    Array.from(document.querySelectorAll(".bot-tracker .bot-date-group")).map(g => ({
      heading: g.querySelector(".bot-date-heading")?.textContent?.trim() ?? "",
      rows: Array.from(g.querySelectorAll(".bot-matter-row")).map(row => ({
        id: row.getAttribute("data-matter-id") || "",
        time: row.querySelector(".bot-matter-time")?.textContent?.trim() || "",
      })),
    })),
  );
  assert.deepEqual(
    afterReload,
    sidebarOrderCheck.afterCrossGroupBump.map(g => ({
      heading: g.heading,
      rows: g.rows.map(r => ({ id: r.id, time: r.time })),
    })),
    "sidebar matter timestamps, grouping, and sort order must persist consistently after reload",
  );

  // Restore secondId selection for open-state persistence checks below.
  await page.evaluate(async (id) => {
    const rt = await import("/src/bots/runtime.ts");
    rt.select(id);
    await new Promise(r => setTimeout(r, 80));
  }, switchCheck.secondId);

  // Bot open-state persistence across normal restart and update restart.
  const secondId = switchCheck.secondId;
  const openUpdatePayload = await page.evaluate(async () => {
    const rt = await import("/src/bots/runtime.ts");
    const store = await import("/src/store.ts");
    await store.applyStagedUpdate(rt.openBotIdsForUpdate());
    return {
      saved: localStorage.getItem(rt.OPEN_BOT_IDS_STORAGE_KEY),
      call: window.calls.findLast(c => c.cmd === "apply_staged_update"),
    };
  });
  assert.equal(openUpdatePayload.saved, JSON.stringify([secondId]));
  assert.deepEqual(openUpdatePayload.call?.openBotIds, [secondId]);

  // 1) Normal reload while open restores the open Bot.
  await page.reload({ waitUntil: "domcontentloaded" });
  await page.locator(".bot-panel").waitFor();
  assert.deepEqual(
    await page.evaluate(async () => [...(await import("/src/bots/runtime.ts")).openBotIds()]),
    [secondId],
  );

  const waitDirectoryReady = async () => {
    await page.evaluate(async () => { window.__botRt = await import("/src/bots/runtime.ts"); });
    await page.waitForFunction(() => window.__botRt.localDirectoryReady());
  };

  // 2) Closing Bot persists closed state and stays closed across reload, while keeping lastUsedBotId intact.
  await page.evaluate(async id => {
    const rt = await import("/src/bots/runtime.ts");
    const store = await import("/src/store.ts");
    rt.closeBotPane(id);
    await store.applyStagedUpdate(rt.openBotIdsForUpdate());
  }, secondId);
  assert.equal(await page.evaluate(async () => localStorage.getItem((await import("/src/bots/runtime.ts")).OPEN_BOT_IDS_STORAGE_KEY)), "[]");
  assert.equal(await page.evaluate(async () => localStorage.getItem((await import("/src/bots/runtime.ts")).LAST_USED_BOT_ID_STORAGE_KEY)), secondId);
  assert.deepEqual(await page.evaluate(() => window.calls.findLast(c => c.cmd === "apply_staged_update")?.openBotIds), []);
  await page.reload({ waitUntil: "domcontentloaded" });
  await waitDirectoryReady();
  assert.deepEqual(await page.evaluate(() => [...window.__botRt.openBotIds()]), []);
  assert.equal(await page.evaluate(() => window.__botRt.lastUsedBotId()), secondId);
  assert.equal(await page.evaluate(() => window.__botRt.lastUsedBot()?.id), secondId);
  assert.equal(await page.locator(".bot-panel").count(), 0);

  // Sending a message to another Bot updates lastUsedBotId immediately and persists across reload.
  await page.evaluate(async firstBotId => {
    await window.__botRt.send(firstBotId, "你好");
  }, id);
  assert.equal(await page.evaluate(() => window.__botRt.lastUsedBotId()), id);
  assert.equal(await page.evaluate(() => localStorage.getItem(window.__botRt.LAST_USED_BOT_ID_STORAGE_KEY)), id);

  // 3) First install / no persisted record stays closed without forcing open or creating a key.
  await page.evaluate(() => {
    localStorage.removeItem(window.__botRt.OPEN_BOT_IDS_STORAGE_KEY);
    localStorage.removeItem(window.__botRt.LAST_USED_BOT_ID_STORAGE_KEY);
  });
  await page.reload({ waitUntil: "domcontentloaded" });
  await waitDirectoryReady();
  assert.deepEqual(await page.evaluate(() => [...window.__botRt.openBotIds()]), []);
  assert.equal(await page.locator(".bot-panel").count(), 0);
  assert.equal(await page.evaluate(() => localStorage.getItem(window.__botRt.OPEN_BOT_IDS_STORAGE_KEY)), null);
  assert.equal(await page.evaluate(() => localStorage.getItem(window.__botRt.LAST_USED_BOT_ID_STORAGE_KEY)), null);

  // 4) Deleted / stale Bot ID in storage is pruned cleanly on startup.
  await page.evaluate(() => {
    localStorage.setItem(window.__botRt.OPEN_BOT_IDS_STORAGE_KEY, JSON.stringify(["deleted-bot-id"]));
    localStorage.setItem(window.__botRt.LAST_USED_BOT_ID_STORAGE_KEY, "deleted-bot-id");
  });
  await page.reload({ waitUntil: "domcontentloaded" });
  await waitDirectoryReady();
  assert.deepEqual(await page.evaluate(() => [...window.__botRt.openBotIds()]), []);
  assert.equal(await page.locator(".bot-panel").count(), 0);
  assert.equal(await page.evaluate(() => localStorage.getItem(window.__botRt.OPEN_BOT_IDS_STORAGE_KEY)), "[]");
  assert.equal(await page.evaluate(() => localStorage.getItem(window.__botRt.LAST_USED_BOT_ID_STORAGE_KEY)), null);

  // 5) Update-restart marker restores open Bot even if WebView2 localStorage missed the flush.
  await page.evaluate(id => {
    localStorage.removeItem(window.__botRt.OPEN_BOT_IDS_STORAGE_KEY);
    sessionStorage.setItem("mock-restore-bots", JSON.stringify([id]));
  }, secondId);
  await page.reload({ waitUntil: "domcontentloaded" });
  await page.locator(".bot-panel").waitFor();
  await waitDirectoryReady();
  assert.deepEqual(await page.evaluate(() => [...window.__botRt.openBotIds()]), [secondId]);
  assert.equal(await page.evaluate(() => localStorage.getItem(window.__botRt.OPEN_BOT_IDS_STORAGE_KEY)), JSON.stringify([secondId]));

  // 6) Update-restart explicit closed marker overrides stale localStorage.
  await page.evaluate(() => {
    sessionStorage.setItem("mock-restore-bots", "[]");
  });
  await page.reload({ waitUntil: "domcontentloaded" });
  await waitDirectoryReady();
  assert.deepEqual(await page.evaluate(() => [...window.__botRt.openBotIds()]), []);
  assert.equal(await page.locator(".bot-panel").count(), 0);
  assert.equal(await page.evaluate(() => localStorage.getItem(window.__botRt.OPEN_BOT_IDS_STORAGE_KEY)), "[]");

  // 7) Matters sidebar open/collapsed state persists across reopen, Bot switch, narrow split-pane reload, and background task updates.
  await page.evaluate(id => {
    localStorage.setItem("nova.bot.paneWidth." + id, "440");
    window.__botRt.select(id);
  }, secondId);
  await page.locator(".bot-panel").waitFor();
  // Inherited "true" from earlier user click.
  await page.locator(".bot-tracker").waitFor({ state: "visible" });
  const collapseBtn = page.locator('.bot-tracker button[aria-label="收起事项栏"]');
  assert.equal(await collapseBtn.getAttribute("aria-expanded"), "true");
  await collapseBtn.click();
  await page.locator(".bot-tracker").waitFor({ state: "hidden" });
  assert.equal(await page.evaluate(() => localStorage.getItem(window.__botRt.BOT_MATTERS_OPEN_STORAGE_KEY)), "false");
  assert.equal(await page.locator(".bot-matters-trigger").getAttribute("aria-expanded"), "false");
  const expandedChatBox = await page.locator(".bot-chat-column").boundingBox();
  assert.ok(expandedChatBox && expandedChatBox.width >= 430, `collapsed matters sidebar must give full 440px split-pane width to chat (got ${expandedChatBox?.width})`);

  // Reopen, switch Bot, and reload: must stay collapsed and never auto-open on task status changes.
  await page.evaluate(async ({ firstId, secondBotId }) => {
    window.__botRt.closeBotPane(secondBotId);
    window.__botRt.select(secondBotId);
    window.__botRt.select(firstId);
  }, { firstId: id, secondBotId: secondId });
  await page.locator(`.bot-panel[data-bot-pane="${id}"]`).waitFor();
  await page.locator(".bot-tracker").waitFor({ state: "hidden" });
  await page.reload({ waitUntil: "domcontentloaded" });
  await page.locator(`.bot-panel[data-bot-pane="${id}"]`).waitFor();
  await page.locator(".bot-tracker").waitFor({ state: "hidden" });
  assert.equal(await page.evaluate(async () => localStorage.getItem((await import("/src/bots/runtime.ts")).BOT_MATTERS_OPEN_STORAGE_KEY)), "false");

  // Background task update while collapsed must NOT force-open the matters sidebar.
  await page.evaluate(async botId => {
    const rt = await import("/src/bots/runtime.ts");
    const current = structuredClone(rt.bots().find(x => x.id === botId));
    if (current && current.tasks.length > 0) {
      const { lines: _ignored, ...body } = current;
      const expected = current.revision;
      body.revision = expected + 1;
      const now = Date.now();
      body.tasks[0] = { ...body.tasks[0], phase: "done", completedAt: now, updatedAt: now };
      await window.__TAURI_INTERNALS__.invoke("personal_bot_store", {
        op: { kind: "commit", id: botId, expected, body, changes: [], append: [], wake: false },
      });
      rt.closeBotPane(botId);
      rt.select(botId);
    }
  }, id);
  await page.locator(".bot-tracker").waitFor({ state: "hidden" });

  // Clearing the key falls back to default collapsed without writing storage prematurely.
  await page.evaluate(async () => {
    localStorage.removeItem((await import("/src/bots/runtime.ts")).BOT_MATTERS_OPEN_STORAGE_KEY);
  });
  await page.reload({ waitUntil: "domcontentloaded" });
  await page.locator(`.bot-panel[data-bot-pane="${id}"]`).waitFor();
  await page.locator(".bot-tracker").waitFor({ state: "hidden" });
  assert.equal(await page.evaluate(async () => localStorage.getItem((await import("/src/bots/runtime.ts")).BOT_MATTERS_OPEN_STORAGE_KEY)), null);

  // 8) Narrow Bot split-pane & narrow desktop window protection: opening a matter never squeezes Bot chat below 380px.
  await page.setViewportSize({ width: 1400, height: 860 });
  await page.evaluate(async ({ botId, workThreadId }) => {
    localStorage.setItem("nova.bot.paneWidth." + botId, "440");
    localStorage.setItem("nova.bot.sidebarWidth." + botId, "460");
    const tabs = await import("/src/sessionTabsStore.ts");
    await tabs.activateTab(workThreadId, { exactThread: true });
    const rt = await import("/src/bots/runtime.ts");
    rt.closeBotPane(botId);
    await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
    rt.select(botId);
  }, { botId: id, workThreadId: first.id });
  const activePane = page.locator(`.bot-panel[data-bot-pane="${id}"]:not(.is-full-stage)`);
  await activePane.waitFor({ state: "visible" });
  const beforeMatterChatBox = await activePane.locator(".bot-chat-column").boundingBox();
  assert.ok(beforeMatterChatBox && beforeMatterChatBox.width >= 438 && beforeMatterChatBox.width <= 442,
    `expected ~439px chat column before opening matter, got ${JSON.stringify(beforeMatterChatBox)}`);

  // Clicking a matter chip inside the narrow 440px Bot pane opens Matter Detail as a right-edge overlay without squeezing chat.
  await activePane.locator(".bot-matter-chip").first().click();
  await activePane.locator(".bot-tracker").waitFor({ state: "visible" });
  await activePane.locator(".bot-tracker").getByText("进度", { exact: true }).waitFor();
  const narrowSplitMetrics = await activePane.evaluate(pane => {
    const host = pane.closest(".bot-panels-host");
    const chat = pane.querySelector(".bot-chat-column");
    const tr = pane.querySelector(".bot-tracker");
    const textarea = pane.querySelector(".bot-composer textarea");
    const hist = pane.querySelector(".bot-history");
    return {
      isOverlay: pane.classList.contains("is-tracker-overlay"),
      paneWidth: pane.getBoundingClientRect().width,
      chatWidth: chat.getBoundingClientRect().width,
      trackerWidth: tr.getBoundingClientRect().width,
      textareaWidth: textarea.getBoundingClientRect().width,
      textareaHeight: textarea.getBoundingClientRect().height,
      docOverflow: document.documentElement.scrollWidth - window.innerWidth,
      hostOverflow: (host?.scrollWidth ?? 0) - (host?.clientWidth ?? 0),
      histOverflow: (hist?.scrollWidth ?? 0) - (hist?.clientWidth ?? 0),
      hasResizer: !!pane.querySelector(".bot-sidebar-resizer"),
      hasScrim: !!pane.querySelector(".bot-tracker-scrim"),
    };
  });
  assert.equal(narrowSplitMetrics.isOverlay, true, "440px Bot pane must switch matters panel to overlay mode");
  assert.equal(narrowSplitMetrics.hasResizer, false, "inline sidebar resizer must be hidden in overlay mode");
  assert.equal(narrowSplitMetrics.hasScrim, true, "overlay mode must render dismiss scrim over left chat strip");
  assert.ok(narrowSplitMetrics.chatWidth >= 380 && Math.abs(narrowSplitMetrics.chatWidth - beforeMatterChatBox.width) <= 1,
    `opening matter in 440px pane must not squeeze Bot chat: before=${beforeMatterChatBox.width}, after=${JSON.stringify(narrowSplitMetrics)}`);
  assert.ok(narrowSplitMetrics.textareaWidth >= 200 && narrowSplitMetrics.textareaHeight <= 42,
    `composer input must remain wide and single-line: ${JSON.stringify(narrowSplitMetrics)}`);
  assert.ok(narrowSplitMetrics.docOverflow <= 0 && narrowSplitMetrics.hostOverflow <= 1 && narrowSplitMetrics.histOverflow <= 1,
    `zero horizontal overflow in narrow Bot pane: ${JSON.stringify(narrowSplitMetrics)}`);

  // Clicking "回复任务" in overlay Matter Detail closes the drawer and uncovers the focused composer.
  await activePane.locator('.bot-tracker button[aria-label="回复任务"]').click();
  await activePane.locator(".bot-tracker").waitFor({ state: "hidden" });
  await activePane.locator(".bot-reply-banner").waitFor({ state: "visible" });
  await page.keyboard.press("Escape");
  await activePane.locator(".bot-reply-banner").waitFor({ state: "hidden" });

  // Direct close from Matter Detail toolbar and scrim click dismissal in overlay mode.
  await activePane.locator(".bot-matter-chip").first().click();
  await activePane.locator(".bot-tracker").waitFor({ state: "visible" });
  await activePane.locator('.bot-tracker button[aria-label="收起事项栏"]').click();
  await activePane.locator(".bot-tracker").waitFor({ state: "hidden" });
  await activePane.locator(".bot-matters-trigger").click();
  await activePane.locator(".bot-tracker").waitFor({ state: "visible" });
  await activePane.locator(".bot-tracker-scrim").click({ position: { x: 16, y: 120 } });
  await activePane.locator(".bot-tracker").waitFor({ state: "hidden" });

  // Wide split window (1500px, default paneWidth): side-by-side layout, and large saved sidebarWidth (460px) is clamped so chat >= 380px.
  await page.setViewportSize({ width: 1500, height: 840 });
  await activePane.locator(".bot-split-resizer").dblclick();
  await page.evaluate(async () => {
    const rt = await import("/src/bots/runtime.ts");
    rt.setMattersOpen(true);
  });
  await activePane.locator(".bot-tracker").waitFor({ state: "visible" });
  await layoutSettled();
  const wideSplitMetrics = await activePane.evaluate(pane => {
    const chat = pane.querySelector(".bot-chat-column").getBoundingClientRect();
    const tr = pane.querySelector(".bot-tracker").getBoundingClientRect();
    return {
      isOverlay: pane.classList.contains("is-tracker-overlay"),
      chatWidth: chat.width,
      trackerWidth: tr.width,
      sideBySide: tr.left >= chat.right - 2,
    };
  });
  assert.equal(wideSplitMetrics.isOverlay, false, "wide split pane must keep side-by-side layout");
  assert.equal(wideSplitMetrics.sideBySide, true, `wide split pane must place tracker to right of chat: ${JSON.stringify(wideSplitMetrics)}`);
  assert.ok(wideSplitMetrics.chatWidth >= 380 && wideSplitMetrics.trackerWidth >= 232,
    `saved 460px sidebarWidth must clamp to preserve >= 380px Bot chat: ${JSON.stringify(wideSplitMetrics)}`);

  // Dragging .bot-sidebar-resizer far left must stop cleanly at chatWidth >= 380px.
  const resizerBox = await activePane.locator(".bot-sidebar-resizer").boundingBox();
  await page.mouse.move(resizerBox.x + resizerBox.width / 2, resizerBox.y + resizerBox.height / 2);
  await page.mouse.down();
  await page.mouse.move(100, resizerBox.y + resizerBox.height / 2, { steps: 6 });
  await page.mouse.up();
  await layoutSettled();
  const afterDragChatBox = await activePane.locator(".bot-chat-column").boundingBox();
  assert.ok(afterDragChatBox && afterDragChatBox.width >= 379.5,
    `dragging sidebar resizer must never compress Bot chat below 380px (got ${afterDragChatBox?.width})`);

  // Continuous window scaling (1500 -> 860 -> 740 -> 1500) with split work session + matters open: zero overflow and automatic overlay/inline transitions.
  for (const vw of [860, 740]) {
    await page.setViewportSize({ width: vw, height: 820 });
    await layoutSettled();
    const scaled = await activePane.evaluate(pane => {
      const host = pane.closest(".bot-panels-host");
      const chat = pane.querySelector(".bot-chat-column");
      const hist = pane.querySelector(".bot-history");
      return {
        isOverlay: pane.classList.contains("is-tracker-overlay"),
        chatWidth: chat.getBoundingClientRect().width,
        docOverflow: document.documentElement.scrollWidth - window.innerWidth,
        hostOverflow: (host?.scrollWidth ?? 0) - (host?.clientWidth ?? 0),
        histOverflow: (hist?.scrollWidth ?? 0) - (hist?.clientWidth ?? 0),
      };
    });
    assert.equal(scaled.isOverlay, true, `narrow desktop window ${vw}px in split mode must use overlay tracker`);
    assert.ok(scaled.chatWidth >= 380, `Bot chat width at ${vw}px window must stay >= 380px (got ${scaled.chatWidth})`);
    assert.ok(scaled.docOverflow <= 0 && scaled.hostOverflow <= 1 && scaled.histOverflow <= 1,
      `zero horizontal overflow at ${vw}px window: ${JSON.stringify(scaled)}`);
  }
  await page.setViewportSize({ width: 1500, height: 840 });
  await layoutSettled();
  assert.equal(await activePane.evaluate(p => p.classList.contains("is-tracker-overlay")), false,
    "widening window back to 1500px restores side-by-side inline matters layout");

  // 9) Pending supplement card ("待补充") skip flow: skip without sending prompt, preserve question, resume chat, and reopen to supplement later.
  const skipBotId = await page.evaluate(async () => {
    const api = window.__TAURI_INTERNALS__, base = api.invoke;
    const rt = await import("/src/bots/runtime.ts");
    const skipBrains = new Map();
    api.invoke = async (cmd, a = {}) => {
      if (cmd === "create_thread" && a.botBrain) {
        const t = await base(cmd, a);
        skipBrains.set(t.id, t);
        return structuredClone(t);
      }
      if (cmd === "get_thread" && skipBrains.has(a.threadId)) {
        return structuredClone(skipBrains.get(a.threadId));
      }
      if (cmd === "send_prompt" && skipBrains.has(a.threadId)) {
        const t = skipBrains.get(a.threadId);
        const input = a.text.split("【用户消息】\n").at(-1);
        const push = item => t.items.push({ id: t.items.length + 1, ...item });
        push({ type: "user", text: a.text });
        if (input === "在吗") {
          push({ type: "assistant", text: "我在，随时继续。" });
          push({ type: "turn", stopReason: "end_turn" });
        } else if (input.includes("排查滚轮抖动需输入")) {
          push({ type: "tool", kind: "bot_dispatch", status: "completed", rawInput: { action: "start", title: "排查滚轮抖动" } });
          push({ type: "turn", stopReason: "bot_handoff" });
        } else {
          push({ type: "tool", kind: "bot_dispatch", status: "completed", rawInput: { action: "continue", title: "排查滚轮抖动" } });
          push({ type: "turn", stopReason: "bot_handoff" });
        }
        return;
      }
      return base(cmd, a);
    };
    const bid = await rt.prepareBotCreate();
    await rt.createBot("跳过验证助手", bid);
    rt.select(bid);
    rt.setMattersOpen(true);
    window.skipBotState = () => rt.bots().find(b => b.id === bid);
    return bid;
  });
  const skipPane = page.locator(`.bot-panel[data-bot-pane="${skipBotId}"]`);
  await skipPane.waitFor({ state: "visible" });
  const skipHistory = skipPane.locator(".bot-history");
  const skipTracker = skipPane.locator(".bot-tracker");
  const skipBox = skipPane.getByLabel("Bot 消息", { exact: true });
  await skipBox.fill("排查滚轮抖动需输入");
  await skipBox.press("Enter");

  const askBubble = skipHistory.locator('.bot-assistant[data-work-status="attention"]');
  await askBubble.waitFor({ state: "visible" });
  const askLineId = await askBubble.evaluate(el => el.closest("[data-line-id]")?.getAttribute("data-line-id") || "");
  assert.ok(askLineId, "pending supplement card must have a data-line-id row");
  const askRow = skipHistory.locator(`[data-line-id="${askLineId}"]`);
  assert.match(await askBubble.innerText(), /待补充/);
  assert.match(await askBubble.innerText(), /需要哪种格式？/);
  await skipTracker.locator('.bot-track-row[data-work-status="attention"]').waitFor({ state: "visible" });
  assert.equal(await skipPane.locator(".bot-nav-badge.is-waiting").count(), 1);

  const askFormLoc = askRow.locator(".bot-ask-form");
  const skipBtn = askFormLoc.getByRole("button", { name: "跳过", exact: true });
  const submitBtn = askFormLoc.getByRole("button", { name: "发送回答", exact: true });
  await skipBtn.waitFor({ state: "visible" });
  assert.equal(await skipBtn.isEnabled(), true);
  assert.equal(await submitBtn.isDisabled(), true);

  const beforeSkipCounts = await page.evaluate(() => ({
    prompts: window.calls.filter(c => c.cmd === "send_prompt").length,
    userLines: window.skipBotState().lines.filter(l => l.role === "user").length,
  }));

  // Clicking "跳过" must NOT send any answer prompt or user line, marks card "已跳过", keeps original question, and clears waiting attention.
  await skipBtn.click();
  const skippedBubble = askRow.locator('.bot-assistant[data-work-status="skipped"]');
  await skippedBubble.waitFor({ state: "visible" });
  assert.match(await skippedBubble.innerText(), /已跳过/);
  assert.match(await skippedBubble.innerText(), /需要哪种格式？/);
  await askFormLoc.getByText("已跳过", { exact: true }).waitFor({ state: "visible" });
  const reopenBtn = askFormLoc.getByRole("button", { name: "补充回答", exact: true });
  await reopenBtn.waitFor({ state: "visible" });
  assert.equal(await askFormLoc.locator("input").isDisabled(), true);
  assert.equal(await askFormLoc.getByRole("button", { name: "跳过", exact: true }).count(), 0);
  assert.equal(await askFormLoc.getByRole("button", { name: "发送回答", exact: true }).count(), 0);

  const afterSkipCounts = await page.evaluate(() => ({
    prompts: window.calls.filter(c => c.cmd === "send_prompt").length,
    userLines: window.skipBotState().lines.filter(l => l.role === "user").length,
    questionSkipped: window.skipBotState().tasks[0]?.questionSkipped,
  }));
  assert.equal(afterSkipCounts.prompts, beforeSkipCounts.prompts, "skipping must not send any prompt");
  assert.equal(afterSkipCounts.userLines, beforeSkipCounts.userLines, "skipping must not append a user chat message");
  assert.equal(afterSkipCounts.questionSkipped, true);
  const skippedMatterRow = skipTracker.locator('.bot-track-row[data-work-status="followup"]');
  await skippedMatterRow.waitFor({ state: "visible" });
  assert.match(await skippedMatterRow.innerText(), /关注/);
  assert.match(await skippedMatterRow.innerText(), /已跳过补充/);
  assert.equal(await skipPane.locator(".bot-nav-badge.is-waiting").count(), 0);

  // Filter drawer: skipped-supplement matter appears in "需要关注", NOT in "已完成"; dismissing turns it to "skipped".
  await skipTracker.getByRole("button", { name: "筛选事项" }).click();
  await skipTracker.locator(".bot-matters-filters").getByRole("button", { name: "已完成", exact: true }).click();
  assert.equal(await skipTracker.locator(".bot-track-row").count(), 0, "skipped matter must never appear under 已完成");
  await skipTracker.locator(".bot-matters-filters").getByRole("button", { name: "需要关注", exact: true }).click();
  assert.equal(await skipTracker.locator('.bot-track-row[data-work-status="followup"]').count(), 1);
  await skipTracker.locator(".bot-matters-filters").getByRole("button", { name: "全部", exact: true }).click();

  // Detail view shows 关注 + 已跳过补充 and supports "不再关注" -> data-work-status="skipped" (never falsely "done").
  await skippedMatterRow.click();
  await skipTracker.locator(".bot-tracker-goal .bot-followup-badge").waitFor({ state: "visible" });
  assert.equal(await skipTracker.locator(".bot-goal-status").innerText(), "已跳过补充");
  await skipTracker.locator(".is-followup-box").getByRole("button", { name: "不再关注", exact: true }).click();
  await skipTracker.locator('.bot-goal-status.is-skipped').waitFor({ state: "visible" });
  assert.equal(await skipTracker.locator(".bot-tracker-goal .bot-followup-badge").count(), 0);
  await skipTracker.getByRole("button", { name: "全部事项" }).click();
  await skipTracker.locator('.bot-track-row[data-work-status="skipped"]').waitFor({ state: "visible" });
  await skipTracker.locator(".bot-matters-filters").getByRole("button", { name: "需要关注", exact: true }).click();
  assert.equal(await skipTracker.locator(".bot-track-row").count(), 0, "dismissed skipped matter leaves 需要关注");
  await skipTracker.locator(".bot-matters-filters").getByRole("button", { name: "已完成", exact: true }).click();
  assert.equal(await skipTracker.locator(".bot-track-row").count(), 0, "dismissed skipped matter still never enters 已完成");
  await skipTracker.locator(".bot-matters-filters").getByRole("button", { name: "全部", exact: true }).click();
  await skipTracker.getByRole("button", { name: "筛选事项" }).click();

  // Bot conversation continues normally without being stuck waiting on the skipped question.
  await skipBox.fill("在吗");
  await skipBox.press("Enter");
  await skipHistory.getByText("我在，随时继续。", { exact: true }).waitFor({ state: "visible" });

  // User can still reopen ("补充回答"), cancel ("取消补充"), or submit a supplement ("发送回答") later.
  await reopenBtn.click();
  assert.equal(await askFormLoc.locator("input").isEnabled(), true);
  await askFormLoc.getByRole("button", { name: "取消补充", exact: true }).click();
  assert.equal(await askFormLoc.locator("input").isDisabled(), true);
  await askFormLoc.getByRole("button", { name: "补充回答", exact: true }).click();
  await askFormLoc.locator("input").fill("改用 JSON 格式");
  await askFormLoc.getByRole("button", { name: "发送回答", exact: true }).click();
  await askFormLoc.getByText("✓ 已回复", { exact: true }).waitFor({ state: "visible" });
  await page.waitForFunction(() => window.skipBotState().tasks.length === 2);
  const supplementState = await page.evaluate(() => {
    const st = window.skipBotState();
    return {
      answeredBy: st.tasks[0].answeredBy,
      secondId: st.tasks[1].id,
      questionSkipped: st.tasks[0].questionSkipped,
      followUpDismissed: st.tasks[0].followUpDismissed,
      dispatchedText: st.tasks[1].dispatchedText,
    };
  });
  assert.equal(supplementState.answeredBy, supplementState.secondId);
  assert.equal(supplementState.questionSkipped, undefined);
  assert.equal(supplementState.followUpDismissed, undefined);
  assert.match(supplementState.dispatchedText, /改用 JSON 格式/);
  console.log("PASS pending supplement card skip, followup/skipped status, filter exclusion from done, and reopen supplement");

  // 10) Standalone follow-ups ("用户曾经说过的事情，没有下文了"):
  //     pre-dispatch skipped ask, deferred plan discussion, pre-dispatch failure, >32-line pagination,
  //     manual "标为关注" on paged-in history, "继续跟进" -> dispatch resolution, and "不再关注" across reload.
  const followBot = await page.evaluate(async () => {
    const api = window.__TAURI_INTERNALS__, base = api.invoke;
    const rt = await import("/src/bots/runtime.ts");
    const followBrains = new Map();
    api.invoke = async (cmd, a = {}) => {
      if (cmd === "create_thread" && a.botBrain) {
        const t = await base(cmd, a);
        followBrains.set(t.id, t);
        return structuredClone(t);
      }
      if (cmd === "get_thread" && followBrains.has(a.threadId)) {
        return structuredClone(followBrains.get(a.threadId));
      }
      if (cmd === "send_prompt" && followBrains.has(a.threadId)) {
        const t = followBrains.get(a.threadId);
        const input = a.text.split("【用户消息】\n").at(-1);
        const push = item => t.items.push({ id: t.items.length + 1, ...item });
        push({ type: "user", text: a.text });
        if (input === "导出月度账单") {
          push({ type: "tool", kind: "bot_ask", status: "completed", rawInput: { question: "导出 PDF 还是 CSV？", options: ["PDF", "CSV"] } });
          push({ type: "turn", stopReason: "bot_handoff" });
        } else if (input === "导出季度汇总") {
          push({ type: "tool", kind: "bot_ask", status: "completed", rawInput: { question: "包含子部门吗？", options: ["包含", "不含"] } });
          push({ type: "turn", stopReason: "bot_handoff" });
        } else if (input === "算了，不用了") {
          push({ type: "assistant", text: "好的，这项先不处理。" });
          push({ type: "turn", stopReason: "end_turn" });
        } else if (input === "登录页改造先聊聊方案，之后再实施") {
          push({ type: "assistant", text: "可以先拆分表单校验与错误提示两步，确认后我再派单。" });
          push({ type: "turn", stopReason: "end_turn" });
        } else if (input === "怎么实现 Excel 导出？") {
          push({ type: "assistant", text: "可以使用 exceljs 流式写出工作簿。" });
          push({ type: "turn", stopReason: "end_turn" });
        } else if (input === "请给我解释一下这次修改的实现细节") {
          push({ type: "assistant", text: "本次主要拆分了表单校验和错误提示两层组件。" });
          push({ type: "turn", stopReason: "end_turn" });
        } else if (input === "这个任务后面还要支持批量导出") {
          push({ type: "assistant", text: "记下了，后续可以在列表页增加批量导出入口。" });
          push({ type: "turn", stopReason: "end_turn" });
        } else if (input === "帮我排查支付回调异常") {
          push({ type: "system", level: "error", text: "模拟派单前网关异常" });
          push({ type: "turn", stopReason: "error" });
        } else if (input === "补充移动端适配") {
          push({ type: "tool", kind: "bot_dispatch", status: "completed", rawInput: { action: "continue", title: "多步跨会话事项" } });
          push({ type: "turn", stopReason: "bot_handoff" });
        } else {
          push({ type: "tool", kind: "bot_dispatch", status: "completed", rawInput: { action: "start", title: "登录页改造实施" } });
          push({ type: "turn", stopReason: "bot_handoff" });
        }
        return;
      }
      return base(cmd, a);
    };
    const bid = await rt.prepareBotCreate();
    await rt.createBot("待跟进助手", bid);
    const rev = rt.bots().find(b => b.id === bid).revision;
    await rt.saveBot({ name: "待跟进助手", remember: false }, bid, rev);
    rt.select(bid);
    rt.setMattersOpen(true);
    window.followBotState = () => rt.bots().find(b => b.id === bid);
    return bid;
  });
  const fPane = page.locator(`.bot-panel[data-bot-pane="${followBot}"]`);
  await fPane.waitFor({ state: "visible" });
  const fHistory = fPane.locator(".bot-history");
  const fTracker = fPane.locator(".bot-tracker");
  const fBox = fPane.getByLabel("Bot 消息", { exact: true });
  const sendFollow = async text => {
    await fBox.fill(text);
    await fBox.press("Enter");
  };

  // (a) Pre-dispatch ask_user: while open, shown in "待你确认" only (not duplicated in "待跟进").
  await sendFollow("导出月度账单");
  await fHistory.getByText("导出 PDF 还是 CSV？", { exact: true }).waitFor({ state: "visible" });
  assert.match(await fTracker.innerText(), /待你确认/);
  assert.equal(await fTracker.locator(".is-followup-item").count(), 0, "open pre-dispatch question must not duplicate in 待跟进");
  // Skipping pre-dispatch ask moves original user appeal into "待跟进" with 关注 + 已跳过确认, and clears urgent waiting badge.
  await fHistory.locator(".bot-ask-form").getByRole("button", { name: "跳过", exact: true }).click();
  const billFollowRow = fTracker.locator(".is-followup-item").filter({ hasText: "导出月度账单" });
  await billFollowRow.waitFor({ state: "visible" });
  assert.match(await billFollowRow.innerText(), /关注/);
  assert.match(await billFollowRow.innerText(), /已跳过确认/);
  assert.equal(await fPane.locator(".bot-nav-badge.is-waiting").count(), 0);

  // (a2) Abandoning a standalone pre-dispatch question ("算了，不用了") closes 待你确认, removes followUp, and clears .is-waiting!
  await sendFollow("导出季度汇总");
  await fHistory.getByText("包含子部门吗？", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await fPane.locator(".bot-nav-badge.is-waiting").count(), 1);
  assert.match(await fTracker.innerText(), /待你确认/);
  await sendFollow("算了，不用了");
  await fHistory.getByText("好的，这项先不处理。", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await fPane.locator(".bot-nav-badge.is-waiting").count(), 0, "abandoning pre-dispatch ask must clear urgent waiting badge");
  assert.doesNotMatch(await fTracker.innerText(), /待你确认/);
  assert.equal(await fTracker.locator(".is-followup-item").filter({ hasText: "导出季度汇总" }).count(), 0,
    "abandoned pre-dispatch ask must not linger as a skipped follow-up");

  // (b) Deferred plan discussion automatically enters "待跟进" (关注 + 尚未跟进), while pure knowledge Q&A does not.
  await sendFollow("登录页改造先聊聊方案，之后再实施");
  await fHistory.getByText(/可以先拆分表单校验/).waitFor({ state: "visible" });
  const planFollowRow = fTracker.locator(".is-followup-item").filter({ hasText: "登录页改造先聊聊方案，之后再实施" });
  await planFollowRow.waitFor({ state: "visible" });
  assert.match(await planFollowRow.innerText(), /关注/);
  assert.match(await planFollowRow.innerText(), /尚未跟进/);

  await sendFollow("怎么实现 Excel 导出？");
  await fHistory.getByText(/可以使用 exceljs/).waitFor({ state: "visible" });
  assert.equal(await fTracker.locator(".is-followup-item").filter({ hasText: "怎么实现 Excel 导出" }).count(), 0);

  // (c) Pre-dispatch failure on a concrete appeal enters "待跟进" with 关注 + 未能派发.
  await sendFollow("帮我排查支付回调异常");
  const failFollowRow = fTracker.locator(".is-followup-item").filter({ hasText: "帮我排查支付回调异常" });
  await failFollowRow.waitFor({ state: "visible" });
  assert.match(await failFollowRow.innerText(), /未能派发/);
  assert.equal(await fPane.locator(".bot-nav-badge").innerText(), "3");

  // (d) Seed an older historical user turn + 36 filler messages so original lines page out of the 32-line window.
  const olderManualLineId = await page.evaluate(async bid => {
    const rt = await import("/src/bots/runtime.ts");
    const { lines, ...body } = structuredClone(rt.bots().find(b => b.id === bid));
    const expected = body.revision++;
    const manualId = crypto.randomUUID();
    const append = [
      { id: manualId, role: "user", at: Date.now() + 1, text: "顺便检查一下旧版归档链接兼容性" },
      { id: crypto.randomUUID(), role: "assistant", at: Date.now() + 2, text: "收到，记下了。" },
      ...Array.from({ length: 36 }, (_, i) => ({
        id: crypto.randomUUID(),
        role: i % 2 === 0 ? "user" : "assistant",
        at: Date.now() + 10 + i,
        text: `分页填充对话 ${i}`,
      })),
    ];
    await window.nativeBotStore({ kind: "commit", id: bid, body, expected, changes: [], append, wake: false });
    rt.select(bid);
    return { manualId, nextRev: expected + 1 };
  }, followBot);
  await page.waitForFunction(rev => window.followBotState()?.revision === rev, olderManualLineId.nextRev);
  // Even with >36 new messages committed (only 32 lines loaded in memory), all 3 unresolved followUps remain visible in 待跟进!
  assert.equal(await page.evaluate(() => window.followBotState().lines.length), 32);
  assert.equal(await fTracker.locator(".is-followup-item").count(), 3);

  // (e) Load older chat history in UI and manually click "标为关注" on the paged-in historical user message.
  while (await fHistory.locator(`[data-line-id="${olderManualLineId.manualId}"]`).count() === 0) {
    await fHistory.getByRole("button", { name: "显示更早的消息" }).click();
  }
  const olderRow = fHistory.locator(`[data-line-id="${olderManualLineId.manualId}"]`);
  await olderRow.locator(".bot-user").click();
  await olderRow.getByRole("button", { name: "标为关注", exact: true }).click();
  const manualFollowRow = fTracker.locator(".is-followup-item").filter({ hasText: "顺便检查一下旧版归档链接兼容性" });
  await manualFollowRow.waitFor({ state: "visible" });
  assert.equal(await fTracker.locator(".is-followup-item").count(), 4);
  assert.equal(await fPane.locator(".bot-nav-badge").innerText(), "4");

  // (f) Click "继续跟进" on the paged-out plan follow-up: quotes original appeal without auto-sending; sending resolves it into a real Task!
  await planFollowRow.getByRole("button", { name: "继续跟进", exact: true }).click();
  await fPane.locator(".bot-reply-banner").filter({ hasText: "登录页改造先聊聊方案" }).waitFor({ state: "visible" });
  assert.equal(await fTracker.locator(".is-followup-item").count(), 4, "clicking 继续跟进 must not clear follow-up before dispatch");
  await sendFollow("按刚才聊的方案开始实施");
  await page.waitForFunction(() => window.followBotState().tasks.length === 1);
  assert.equal(await fTracker.locator(".is-followup-item").filter({ hasText: "登录页改造先聊聊方案" }).count(), 0,
    "dispatched follow-up must be removed from standalone followUps so only the Task matter remains");
  assert.equal(await fTracker.locator(".is-followup-item").count(), 3);

  // (f2) Replying to an existing Task: ordinary explanation follow-up does NOT add a followUp, while explicit deferred new requirement DOES!
  const dispatchedTask = await page.evaluate(() => window.followBotState().tasks[0]);
  await page.evaluate(async ({ bid, task }) => {
    const rt = await import("/src/bots/runtime.ts");
    await rt.send(bid, "请给我解释一下这次修改的实现细节", undefined, crypto.randomUUID(), [], {
      kind: "task",
      id: task.id,
      title: task.title,
      phase: task.phase,
    });
  }, { bid: followBot, task: dispatchedTask });
  await fHistory.getByText(/本次主要拆分了表单校验/).waitFor({ state: "visible" });
  assert.equal(await fTracker.locator(".is-followup-item").count(), 3, "ordinary explanation on existing task must not create followUp");

  await page.evaluate(async ({ bid, task }) => {
    const rt = await import("/src/bots/runtime.ts");
    await rt.send(bid, "这个任务后面还要支持批量导出", undefined, crypto.randomUUID(), [], {
      kind: "task",
      id: task.id,
      title: task.title,
      phase: task.phase,
    });
  }, { bid: followBot, task: dispatchedTask });
  await fHistory.getByText(/列表页增加批量导出入口/).waitFor({ state: "visible" });
  await fTracker.locator(".is-followup-item").filter({ hasText: "这个任务后面还要支持批量导出" }).waitFor({ state: "visible" });
  assert.equal(await fTracker.locator(".is-followup-item").count(), 4);
  await fTracker.locator(".is-followup-item").filter({ hasText: "这个任务后面还要支持批量导出" }).getByRole("button", { name: "不再关注", exact: true }).click();
  await page.waitForFunction(() => window.followBotState().followUps?.length === 3);

  // (f3) Multi-step matter where Step 1's threadUpdatedAt is newer than Step 2 (skipped waiting):
  //      Detail view's "继续跟进" and "不再关注" MUST both target Step 2 (the actual skipped step)!
  const multiStepIds = await page.evaluate(async bid => {
    const rt = await import("/src/bots/runtime.ts");
    const storeMod = await import("/src/store.ts");
    const { lines, ...body } = structuredClone(rt.bots().find(b => b.id === bid));
    const expected = body.revision++;
    const now = Date.now();
    const step1Id = "11111111-1111-4111-8111-111111111111";
    const step2Id = "22222222-2222-4222-8222-222222222222";
    const matter = { id: step1Id, title: "多步跨会话事项" };
    body.tasks.push(
      {
        id: step1Id,
        request: step1Id,
        title: matter.title,
        stepTitle: "第一步已完成",
        matter,
        phase: "done",
        target: { agentKind: "lyra", model: "test/work" },
        after: 1,
        started: now - 5000,
        updatedAt: now - 4000,
        completedAt: now - 4000,
        linked: true,
      },
      {
        id: step2Id,
        request: step2Id,
        title: matter.title,
        stepTitle: "第二步跳过补充",
        matter,
        phase: "waiting",
        question: "需要同时更新移动端吗？",
        questionSkipped: true,
        target: { agentKind: "lyra", model: "test/work" },
        after: 1,
        started: now - 3000,
        updatedAt: now - 2000,
        linked: true,
      },
    );
    await window.nativeBotStore({ kind: "commit", id: bid, body, expected, changes: [], append: [], wake: false });
    // Make Step 1's workspace thread updatedAt NEWER than Step 2's updatedAt!
    storeMod.setState(s => {
      s.threads.push(
        { id: step1Id, title: "第一步会话", cwd: "/synthetic", updatedAt: now + 9000, running: false, agentKind: "lyra", model: "test/work" },
        { id: step2Id, title: "第二步会话", cwd: "/synthetic", updatedAt: now - 2000, running: false, agentKind: "lyra", model: "test/work" },
      );
    });
    rt.select(bid);
    return { step1Id, step2Id, nextRev: expected + 1 };
  }, followBot);
  await page.waitForFunction(rev => window.followBotState()?.revision === rev, multiStepIds.nextRev);
  const multiRow = fTracker.locator(`.bot-matter-row[data-matter-id="${multiStepIds.step1Id}"]`);
  await multiRow.waitFor({ state: "visible" });
  assert.equal(await multiRow.getAttribute("data-work-status"), "followup");
  await multiRow.click();
  await fTracker.locator(".is-followup-box").getByRole("button", { name: "不再关注", exact: true }).click();
  await fTracker.locator(".bot-goal-status.is-skipped").waitFor({ state: "visible" });
  const dismissedStep = await page.evaluate(s2 => window.followBotState().tasks.find(t => t.id === s2)?.followUpDismissed, multiStepIds.step2Id);
  assert.equal(dismissedStep, true, "不再关注 in detail must target the exact skipped step even when an earlier step has newer threadUpdatedAt");
  // Reset followUpDismissed on step2 to also prove "继续跟进" targets step2Id (setting step2.answeredBy on dispatch)!
  const resetRev = await page.evaluate(async ({ bid, s2 }) => {
    const rt = await import("/src/bots/runtime.ts");
    const { lines, ...body } = structuredClone(rt.bots().find(b => b.id === bid));
    const expected = body.revision++;
    delete body.tasks.find(t => t.id === s2).followUpDismissed;
    await window.nativeBotStore({ kind: "commit", id: bid, body, expected, changes: [], append: [], wake: false });
    rt.select(bid);
    return expected + 1;
  }, { bid: followBot, s2: multiStepIds.step2Id });
  await page.waitForFunction(rev => window.followBotState()?.revision === rev, resetRev);
  await fTracker.locator(".is-followup-box").getByRole("button", { name: "继续跟进", exact: true }).click();
  await fPane.locator(".bot-reply-banner").filter({ hasText: "多步跨会话事项" }).waitFor({ state: "visible" });
  await sendFollow("补充移动端适配");
  await page.waitForFunction(s2 => !!window.followBotState().tasks.find(t => t.id === s2)?.answeredBy, multiStepIds.step2Id);
  await fTracker.getByRole("button", { name: "全部事项" }).click();

  // (g) Click "不再关注" on "导出月度账单" -> removed immediately; search matches remaining follow-ups; reload preserves remaining followUps!
  await billFollowRow.getByRole("button", { name: "不再关注", exact: true }).click();
  await page.waitForFunction(() => window.followBotState().followUps?.length === 2);
  assert.equal(await fTracker.locator(".is-followup-item").filter({ hasText: "导出月度账单" }).count(), 0);
  assert.equal(await fTracker.locator(".is-followup-item").count(), 2);

  await fTracker.getByRole("button", { name: "筛选事项" }).click();
  const fSearch = fTracker.getByLabel("搜索事项", { exact: true });
  await fSearch.fill("未能派发");
  assert.equal(await fTracker.locator(".is-followup-item").count(), 1);
  assert.match(await fTracker.locator(".is-followup-item").innerText(), /排查支付回调异常/);
  await fSearch.fill("");
  await fTracker.locator(".bot-matters-filters").getByRole("button", { name: "已完成", exact: true }).click();
  assert.equal(await fTracker.locator(".is-followup-item").count(), 0);
  await fTracker.locator(".bot-matters-filters").getByRole("button", { name: "需要关注", exact: true }).click();
  assert.equal(await fTracker.locator(".is-followup-item").count(), 2);
  await fTracker.locator(".bot-matters-filters").getByRole("button", { name: "全部", exact: true }).click();

  await page.reload({ waitUntil: "domcontentloaded" });
  await page.waitForFunction(async () => !!(await import("/src/store.ts")).state.settings);
  const reloadedFollowPane = page.locator(`.bot-panel[data-bot-pane="${followBot}"]`);
  await reloadedFollowPane.waitFor({ state: "visible" });
  assert.equal(await reloadedFollowPane.locator(".bot-tracker .is-followup-item").count(), 2);
  assert.equal(await reloadedFollowPane.locator(".bot-tracker .is-followup-item").filter({ hasText: "导出月度账单" }).count(), 0);
  assert.equal(await reloadedFollowPane.locator(".bot-tracker .is-followup-item").filter({ hasText: "导出季度汇总" }).count(), 0);
  assert.doesNotMatch(await reloadedFollowPane.locator(".bot-tracker").innerText(), /待你确认/);
  assert.equal(await reloadedFollowPane.locator(".bot-nav-badge.is-waiting").count(), 0);
  console.log("PASS standalone follow-ups: pre-dispatch skip, deferred chat, failure, >32-line pagination, manual mark on older history, continue-to-task resolution, search/filter, dismiss, and reload persistence");

  console.log("PASS reload after handoff and before worker creation");
  console.log("PASS pending inbox, inline question, history isolation, delayed worker, fresh CLI session, grouped timeline");
  console.log("PASS manual stop updates Bot matter immediately and stops listing cancelled task on subsequent turns");
  console.log("PASS wait-step chaining (A -> B -> C), failure blocking, cancel-wait, and markdown table layout");
  console.log("PASS bot open-state persistence and update-restart restore (open, closed, fresh, stale, marker override)");
  console.log("PASS matters sidebar default-collapsed and last-choice inheritance across reopen, switch, task updates, and reload");
  console.log("PASS narrow Bot pane & narrow window protect >= 380px Bot chat via right-edge overlay drawer and return to side-by-side on wide windows");
} finally {store.close();await browser?.close();await server.close();}
