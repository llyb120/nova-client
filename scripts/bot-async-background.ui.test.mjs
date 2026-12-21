// End-to-end test: Bot runs on full ordinary Lyra sessions and automatically
// promotes long-running turns to background async tasks without blocking chat.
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
  await page.addInitScript(nativeFixture);
  await page.goto(server.resolvedUrls.local[0], { waitUntil: "domcontentloaded" });

  const result = await page.evaluate(async () => {
    const rt = await import("/src/bots/runtime.ts");
    // Tighten thresholds for deterministic fast test execution.
    rt.setBrainBackgroundBudget({ foregroundMs: 450, slowToolMs: 250, streamGraceMs: 700 });

    const api = window.__TAURI_INTERNALS__;
    const base = api.invoke;
    const brains = new Map();
    const prompts = [];
    const promotedCalls = [];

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
      if (cmd === "get_thread" && brains.has(a.threadId)) {
        return structuredClone(brains.get(a.threadId));
      }
      if (cmd === "bot_promote_brain_to_work" && brains.has(a.threadId)) {
        const t = brains.get(a.threadId);
        t.botBrain = false;
        t.personalWork = true;
        t.owner = a.botId;
        t.title = "Bot · " + String(a.title || "后台处理").slice(0, 48);
        promotedCalls.push({ threadId: t.id, title: t.title, requestId: a.requestId });
        return {
          id: t.id,
          title: t.title,
          running: t.running,
          target: { agentKind: "lyra", model: t.model || "test/light" },
          reasoningEffort: null,
        };
      }
      if (cmd === "bot_work_status" && brains.has(a.threadId)) {
        const t = brains.get(a.threadId);
        if (t.owner !== a.botId) return null;
        const turn = t.items.find(i => i.type === "turn" && i.id > a.after);
        const slice = turn ? t.items.filter(i => i.id > a.after && i.id < turn.id) : [];
        const lastAsst = [...slice].reverse().find(i => i.type === "assistant" && i.text?.trim());
        return {
          confirmed: t.model || "test/light",
          running: t.running,
          cursor: t.items.length,
          target: { agentKind: "lyra", model: t.model || "test/light" },
          report: turn ? { id: turn.id, answer: lastAsst?.text || "", reason: turn.stopReason } : null,
        };
      }
      if (cmd === "send_prompt" && brains.has(a.threadId)) {
        const t = brains.get(a.threadId);
        prompts.push({ threadId: t.id, text: a.text });
        const push = item => t.items.push({ id: t.items.length + 1, ts: Date.now(), ...item });
        push({ type: "user", text: a.text });
        t.running = true;
        const userMsg = a.text.slice(a.text.lastIndexOf("【用户消息】")).split("\n").at(-1);

        if (userMsg === "重新列出d盘目录") {
          // Fast ordinary Lyra tool turn completes inline (< budget)
          push({ type: "tool", toolCallId: "bash-1", kind: "bash", title: "bash", status: "completed", content: [], locations: [] });
          push({ type: "assistant", text: "D 盘一级目录：\n- `D:\\code`\n- `D:\\tmp`" });
          push({ type: "turn", stopReason: "end_turn" });
          t.running = false;
        } else if (userMsg === "扫描整个D盘占用空间") {
          // Long-running tool stays running past slowToolMs -> must auto-promote to background
          push({ type: "tool", toolCallId: "bash-slow", kind: "bash", title: "扫描 D 盘空间", status: "running", content: [], locations: [] });
          window.finishSlowTask = () => {
            t.items[t.items.length - 1].status = "completed";
            push({ type: "assistant", text: "扫描完成：\n\n| 目录 | 占用 |\n|---|---|\n| `D:\\code` | 42 GB |\n| `D:\\tmp` | 3 GB |" });
            push({ type: "turn", stopReason: "end_turn" });
            t.running = false;
          };
        } else if (userMsg === "顺便问下2+2等于几") {
          push({ type: "assistant", text: "2 + 2 = 4。" });
          push({ type: "turn", stopReason: "end_turn" });
          t.running = false;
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
    await rt.saveBot(
      { name: "异步测试", remember: false, profile: { cwd: "/synthetic", freshScratch: false, roam: null, quote: "", agentKind: "lyra", model: "test/worker", mode: "build", reasoningEffort: "" } },
      id,
      rt.bots().find(b => b.id === id).revision,
    );

    // 1. Fast turn ("重新列出d盘目录") runs directly on ordinary Lyra brain and replies inline.
    await rt.send(id, "重新列出d盘目录");
    const afterFast = structuredClone(rt.bots().find(b => b.id === id));

    // 2. Long-running turn auto-promotes to background async and unblocks the Bot.
    await rt.send(id, "扫描整个D盘占用空间");
    const afterPromote = structuredClone(rt.bots().find(b => b.id === id));

    // 3. While slow task is STILL running in the background, Bot immediately handles a new message!
    await rt.send(id, "顺便问下2+2等于几");
    const afterConcurrent = structuredClone(rt.bots().find(b => b.id === id));

    // 4. Slow background task finishes asynchronously; watchBots/reconcile delivers full Markdown back to chat!
    window.finishSlowTask();
    const deadline = Date.now() + 4000;
    while (Date.now() < deadline) {
      const cur = rt.bots().find(b => b.id === id);
      if (cur?.tasks.some(t => t.phase === "done")) break;
      await new Promise(r => setTimeout(r, 100));
    }
    const afterComplete = structuredClone(rt.bots().find(b => b.id === id));

    return { afterFast, afterPromote, afterConcurrent, afterComplete, promotedCalls, prompts };
  });

  // 1. Fast turn stayed inline without creating a background task
  assert.equal(result.afterFast.tasks.length, 0);
  assert.match(result.afterFast.lines.at(-1).text, /D:\\code/);
  assert.ok(result.afterFast.brainThreadId, "fast turn preserves brainThreadId");

  // 2. Slow turn promoted cleanly and unblocked Bot (pending cleared, brainThreadId detached)
  assert.equal(result.promotedCalls.length, 1);
  assert.equal(result.afterPromote.pending, undefined, "Bot must be unblocked after background promotion");
  assert.equal(result.afterPromote.brainThreadId, undefined, "promoted thread detached from brainThreadId");
  assert.equal(result.afterPromote.tasks.length, 1);
  assert.equal(result.afterPromote.tasks[0].phase, "running");
  assert.equal(result.afterPromote.tasks[0].background, true);
  assert.match(result.afterPromote.lines.at(-1).text, /自动转入后台异步处理/);

  // 3. Concurrent chat message succeeded IMMEDIATELY while slow task was still running!
  assert.equal(result.afterConcurrent.tasks[0].phase, "running", "background task still running during concurrent chat");
  assert.equal(result.afterConcurrent.lines.at(-1).text, "2 + 2 = 4。");
  assert.notEqual(result.afterConcurrent.brainThreadId, result.afterPromote.tasks[0].id, "new brain session spawned for concurrent chat");
  const thirdPrompt = result.prompts.at(-1).text;
  assert.match(thirdPrompt, /当前后台运行中的任务/, "fresh brain receives active background task list");
  assert.match(thirdPrompt, /近期对话上下文/, "fresh brain receives recent chat excerpts");

  // 4. Async completion delivered full Markdown report automatically
  assert.equal(result.afterComplete.tasks[0].phase, "done");
  assert.match(result.afterComplete.lines.at(-1).text, /42 GB/);
  assert.match(result.afterComplete.lines.at(-1).text, /3 GB/);
  assert.doesNotMatch(result.afterComplete.lines.at(-1).text, /验证：未报告/);

  console.log("PASS: ordinary Lyra Bot brain + auto-async background promotion + non-blocking concurrent chat + full Markdown delivery");
} finally {
  sqlite.close();
  await browser?.close();
  await server.close();
}
