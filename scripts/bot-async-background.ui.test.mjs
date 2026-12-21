// End-to-end test: Option 1 architecture — persistent Bot brain (no fork) +
// silent read-only timeout handoff onto the inferred work executor (context/habits/history) +
// sanitized background work thread UI + automatic Bot memory extraction.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";

const server = await createServer({ logLevel: "error", server: { host: "127.0.0.1", port: 5199, strictPort: false } });
const sqlite = testHostStore();
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.TEST_BROWSER || process.env.CHROMIUM_PATH || (existsSync("/usr/bin/chromium") ? "/usr/bin/chromium" : undefined),
  });
  const page = await browser.newPage({ viewport: { width: 1280, height: 840 } });
  await page.route("**/*", r => new URL(r.request().url()).hostname === "127.0.0.1" ? r.continue() : r.abort());
  await page.exposeFunction("nativeBotStore", sqlite.run);
  // Seed user's historical session habits on /synthetic BEFORE nativeFixture boots,
  // so load_threads & list_threads return the stronger model habit (different from Bot's lightweight brain).
  await page.addInitScript(() => {
    if (!sessionStorage.getItem("mock-work")) {
      sessionStorage.setItem("mock-work", JSON.stringify([
        { id: "hist-1", title: "历史开发 1", cwd: "/synthetic", agentKind: "lyra", model: "test/override/variant/high", createdAt: 100, updatedAt: 900, running: false, starred: false, unreadTurns: 0, items: [] },
        { id: "hist-2", title: "历史开发 2", cwd: "/synthetic", agentKind: "lyra", model: "test/override/variant/high", createdAt: 100, updatedAt: 850, running: false, starred: false, unreadTurns: 0, items: [] },
      ]));
    }
  });
  await page.addInitScript(nativeFixture);
  await page.goto(server.resolvedUrls.local[0], { waitUntil: "domcontentloaded" });

  const result = await page.evaluate(async () => {
    const rt = await import("/src/bots/runtime.ts");
    const storeMod = await import("/src/store.ts");
    // Tighten thresholds for deterministic fast test execution.
    rt.setBrainBackgroundBudget({ foregroundMs: 450, slowToolMs: 250, streamGraceMs: 700 });
    await storeMod.refreshThreads();

    const api = window.__TAURI_INTERNALS__;
    const base = api.invoke;
    const brains = new Map();
    const bgWorkers = new Map();
    const prompts = [];
    const rollbacks = [];
    const workerCreates = [];
    const workerPrompts = [];
    const memoryExtractions = [];

    api.invoke = async (cmd, a = {}) => {
      if (cmd === "create_thread" && a.botBrain) {
        const id = crypto.randomUUID();
        const t = {
          ...(await base(cmd, a)),
          id,
          title: "Bot 大脑",
          botBrain: true,
          running: false,
          items: [],
        };
        brains.set(id, t);
        return structuredClone(t);
      }
      if (cmd === "create_thread" && a.botLink) {
        const created = await base(cmd, a);
        const t = {
          ...created,
          id: a.botLink.requestId,
          owner: a.botLink.botId,
          personalWork: true,
          botBrain: false,
          running: false,
          items: [],
        };
        bgWorkers.set(t.id, t);
        workerCreates.push({ id: t.id, cwd: a.cwd, model: a.model, agentKind: a.agentKind });
        return structuredClone(t);
      }
      if (cmd === "get_thread" && brains.has(a.threadId)) {
        return structuredClone(brains.get(a.threadId));
      }
      if (cmd === "get_thread" && bgWorkers.has(a.threadId)) {
        return structuredClone(bgWorkers.get(a.threadId));
      }
      if (cmd === "cancel_turn" && brains.has(a.threadId)) {
        const t = brains.get(a.threadId);
        t.running = false;
        const nextId = t.items.reduce((m, i) => Math.max(m, i.id), 0) + 1;
        t.items.push({ id: nextId, type: "turn", stopReason: "cancelled", ts: Date.now() });
        return;
      }
      if (cmd === "bot_rollback_brain_turn" && brains.has(a.threadId)) {
        const t = brains.get(a.threadId);
        const after = Number(a.afterItemId || 0);
        t.items = t.items.filter(i => i.id <= after);
        t.running = false;
        rollbacks.push({
          threadId: t.id,
          afterItemId: after,
          userInput: a.userInput,
          remainingItems: structuredClone(t.items),
        });
        return;
      }
      if (cmd === "personal_bot_summarize") {
        memoryExtractions.push({ input: a.input, model: a.model });
        if (String(a.input || "").includes("D盘")) {
          return JSON.stringify({
            memories: [{ kind: "fact", scope: "global", key: "常用磁盘", value: "经常在 `D:\\code` 排查磁盘空间" }],
          });
        }
        return JSON.stringify({ memories: [] });
      }
      if (cmd === "bot_work_status" && bgWorkers.has(a.threadId)) {
        const t = bgWorkers.get(a.threadId);
        if (t.owner !== a.botId) return null;
        let matched = !a.expected;
        let lastAsst = "";
        let turn = null;
        for (const item of t.items.filter(i => i.id > a.after)) {
          if (item.type === "user") {
            matched = !a.expected || item.text.trim() === String(a.expected).trim();
            lastAsst = "";
          } else if (item.type === "assistant" && item.text?.trim()) {
            lastAsst = item.text;
          } else if (item.type === "turn" && matched) {
            turn = item;
            break;
          }
        }
        return {
          confirmed: t.model || "",
          running: t.running,
          cursor: t.items.length,
          target: { agentKind: t.agentKind || "lyra", model: t.model || "" },
          report: turn ? { id: turn.id, answer: lastAsst, reason: turn.stopReason } : null,
        };
      }
      if (cmd === "send_prompt" && bgWorkers.has(a.threadId)) {
        const t = bgWorkers.get(a.threadId);
        const push = item => t.items.push({ id: t.items.reduce((m, i) => Math.max(m, i.id), 0) + 1, ts: Date.now(), ...item });
        push({ type: "user", text: a.displayText || a.text });
        t.running = true;
        workerPrompts.push({
          threadId: t.id,
          text: a.text,
          displayText: a.displayText,
          hiddenContext: a.hiddenContext,
          uiItems: structuredClone(t.items),
        });
        window.finishSlowWorker = () => {
          push({ type: "assistant", text: "扫描完成：\n\n| 目录 | 占用 |\n|---|---|\n| `D:\\code` | 42 GB |\n| `D:\\tmp` | 3 GB |" });
          push({ type: "turn", stopReason: "end_turn" });
          t.running = false;
        };
        return;
      }
      if (cmd === "send_prompt" && brains.has(a.threadId)) {
        const t = brains.get(a.threadId);
        prompts.push({ threadId: t.id, text: a.text });
        const push = item => t.items.push({ id: t.items.reduce((m, i) => Math.max(m, i.id), 0) + 1, ts: Date.now(), ...item });
        push({ type: "user", text: a.text });
        t.running = true;
        const userMsg = a.text.slice(a.text.lastIndexOf("【用户消息】")).split("\n").at(-1);

        if (userMsg === "重新列出d盘目录") {
          push({ type: "tool", toolCallId: "ls-1", kind: "search", title: "Lyra / ls", status: "completed", content: [], locations: [] });
          push({ type: "assistant", text: "D 盘一级目录：\n- `D:\\code`\n- `D:\\tmp`" });
          push({ type: "turn", stopReason: "end_turn" });
          t.running = false;
        } else if (userMsg === "扫描整个D盘占用空间") {
          // One completed read-only clue + one slow read-only tool -> triggers Option 1 cancel + rollback + inferred worker handoff!
          push({ type: "tool", toolCallId: "ls-clue", kind: "search", title: "Lyra / ls · D:\\", status: "completed", content: [{ text: "code, tmp" }], locations: [] });
          push({ type: "tool", toolCallId: "du-slow", kind: "execute", title: "Lyra / bash", rawInput: { command: "Get-ChildItem D:\\" }, status: "running", content: [], locations: [] });
        } else if (userMsg === "顺便问下2+2等于几") {
          push({ type: "assistant", text: "2 + 2 = 4。" });
          push({ type: "turn", stopReason: "end_turn" });
          t.running = false;
        } else if (userMsg === "？？不是告诉你了吗") {
          // Pure thinking turn (0 tools) lasting longer than foregroundMs must NEVER hand off to a background work session!
          setTimeout(() => {
            push({ type: "assistant", text: "抱歉刚才没接上，我马上接着看 lyra 的实现。" });
            push({ type: "turn", stopReason: "end_turn" });
            t.running = false;
          }, 520);
        } else if (userMsg === "直接修改这个小文件") {
          // Mutating edit tool taking longer than slowToolMs must NEVER be cancelled/replayed in a new background worker!
          push({ type: "tool", toolCallId: "edit-1", kind: "edit", title: "Lyra / edit", status: "running", content: [], locations: [] });
          setTimeout(() => {
            t.items[t.items.length - 1].status = "completed";
            push({ type: "assistant", text: "已修改完成。" });
            push({ type: "turn", stopReason: "end_turn" });
            t.running = false;
          }, 360);
        } else {
          push({ type: "assistant", text: "收到。" });
          push({ type: "turn", stopReason: "end_turn" });
          t.running = false;
        }
        return;
      }
      return base(cmd, a);
    };

    const id = crypto.randomUUID();
    await rt.createBot("异步测试", id);

    // 1. Fast turn runs directly on Bot's lightweight brain and replies inline.
    await rt.send(id, "重新列出d盘目录");
    const afterFast = structuredClone(rt.bots().find(b => b.id === id));

    // 2. Long-running read-only turn cancels + rolls back persistent brain (NO FORK!)
    //    and silently hands off to a brand-new work session using the INFERRED history executor!
    const liveObserved = [];
    const pollLive = setInterval(() => {
      const l = rt.getBotLive(id);
      if (l) liveObserved.push(structuredClone(l));
    }, 40);
    await rt.send(id, "扫描整个D盘占用空间");
    clearInterval(pollLive);
    const afterHandoff = structuredClone(rt.bots().find(b => b.id === id));

    // 3. While background worker runs, Bot immediately handles a new message on the EXACT SAME persistent brain!
    await rt.send(id, "顺便问下2+2等于几");
    const afterConcurrent = structuredClone(rt.bots().find(b => b.id === id));

    // 4. Slow background worker finishes asynchronously; full Markdown delivered seamlessly + memory extracted!
    window.finishSlowWorker();
    const deadline = Date.now() + 5000;
    while (Date.now() < deadline) {
      const cur = rt.bots().find(b => b.id === id);
      if (cur?.tasks.some(t => t.phase === "done") && cur.memory.length > 0) break;
      await new Promise(r => setTimeout(r, 100));
    }
    const afterComplete = structuredClone(rt.bots().find(b => b.id === id));

    // 5. Pure thinking turn (0 tools, > foregroundMs) must stay in Bot chat and NEVER spawn a background work session!
    await rt.send(id, "？？不是告诉你了吗");
    const afterPureThink = structuredClone(rt.bots().find(b => b.id === id));

    // 6. Mutating edit tool exceeding slowToolMs must finish in-place without cancel/replay!
    await rt.send(id, "直接修改这个小文件");
    const afterMutating = structuredClone(rt.bots().find(b => b.id === id));

    return {
      afterFast,
      afterHandoff,
      afterConcurrent,
      afterComplete,
      afterPureThink,
      afterMutating,
      rollbacks,
      workerCreates,
      workerPrompts,
      prompts,
      liveObserved,
      memoryExtractions,
    };
  });

  // 1. Fast turn stayed inline on Bot's lightweight brain
  assert.equal(result.afterFast.tasks.length, 0);
  assert.match(result.afterFast.lines.at(-1).text, /D:\\code/);
  const brainId = result.afterFast.brainThreadId;
  assert.ok(brainId, "fast turn creates persistent brainThreadId");

  // 2. Read-only timeout handoff: NO fork, brain rolled back cleanly, new worker uses INFERRED history model!
  assert.equal(result.rollbacks.length, 1);
  assert.equal(result.rollbacks[0].threadId, brainId);
  assert.ok(result.rollbacks[0].remainingItems.length > 0, "prior Turn 1 preserved in persistent brain");
  assert.equal(result.afterHandoff.brainThreadId, brainId, "Bot keeps the EXACT SAME persistent brainThreadId (no fork!)");
  assert.equal(result.afterHandoff.pending, undefined, "Bot must be unblocked after silent handoff");
  assert.equal(result.workerCreates.length, 1);
  assert.equal(result.workerCreates[0].model, "test/override/variant/high", "background worker uses inferred history executor, NOT Bot's lightweight brain model");
  assert.equal(result.workerPrompts.length, 1);
  assert.equal(result.workerPrompts[0].uiItems.length, 1, "background work session has zero prior Bot chat history");
  assert.equal(result.workerPrompts[0].uiItems[0].text, "扫描整个D盘占用空间", "background work session shows raw user input only");
  assert.match(result.workerPrompts[0].hiddenContext || "", /Lyra \/ ls/, "completed read-only clue passed via hiddenContext");
  assert.match(result.workerPrompts[0].hiddenContext || "", /重新列出d盘目录/, "recent Bot conversation context passed via hiddenContext");
  // Silent UX: no transition notice bubble and zero tool calls exposed in Bot live status
  assert.equal(result.afterHandoff.lines.length, result.afterFast.lines.length + 1);
  assert.equal(result.afterHandoff.lines.at(-1).role, "user");
  assert.ok(result.liveObserved.every(l => !l.tools?.length && !/正在执行|bash|扫描/.test(l.phase || "")), "Bot live status must never expose tool calls");

  // 3. Concurrent chat message reuses the EXACT SAME persistent brainThreadId without re-seeding
  assert.equal(result.afterConcurrent.tasks[0].phase, "running");
  assert.equal(result.afterConcurrent.lines.at(-1).text, "2 + 2 = 4。");
  assert.equal(result.afterConcurrent.brainThreadId, brainId);
  const thirdPrompt = result.prompts[2];
  assert.equal(thirdPrompt.threadId, brainId);
  assert.match(thirdPrompt.text, /当前后台运行中的任务/);
  assert.doesNotMatch(thirdPrompt.text, /【近期对话上下文】/, "persistent brain keeps native history without re-seeding");

  // 4. Async completion delivered seamlessly as normal assistant bubble (no workUpdate, no task link) + memory extracted!
  assert.equal(result.afterComplete.tasks[0].phase, "done");
  const doneLine = result.afterComplete.lines.at(-1);
  assert.equal(doneLine.workUpdate, undefined, "completed background reply looks like a natural assistant bubble");
  assert.equal(doneLine.task, undefined, "completed silent background reply hides '打开工作会话' link");
  assert.match(doneLine.text, /42 GB/);
  assert.match(doneLine.text, /3 GB/);
  assert.doesNotMatch(doneLine.text, /· 完成|验证：未报告/);
  assert.ok(result.afterComplete.memory.some(m => m.key === "常用磁盘" && m.scope === "" && !m.value.includes("`")), "background completion triggers sanitized global memory extraction");

  // 5. Pure thinking turn (> foregroundMs, 0 tools) stayed in Bot chat and did NOT spawn a work session
  assert.equal(result.workerCreates.length, 1, "pure thinking turn must never spawn a background work session");
  assert.match(result.afterPureThink.lines.at(-1).text, /抱歉刚才没接上/);

  // 6. Mutating edit tool was NOT cancelled or handed off (no double-execution of side effects)
  assert.equal(result.workerCreates.length, 1, "mutating tool must not spawn duplicate background handoff");
  assert.equal(result.afterMutating.lines.at(-1).text, "已修改完成。");

  console.log("PASS: Option 1 persistent brain (no fork) + inferred history executor handoff + sanitized background UI + silent UX + auto memory extraction + mutation safety");
} finally {
  sqlite.close();
  await browser?.close();
  await server.close();
}
