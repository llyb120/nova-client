// End-to-end Bot retry, live status, non-retryable 404/401, and anti-duplicate-dispatch verification.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";

const server = await createServer({
  logLevel: "error",
  server: { host: "127.0.0.1", port: 5218, strictPort: false },
});
const store = testHostStore();
let browser;

const winBrowser = [
  "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
  "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
  "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
].find(p => existsSync(p));

try {
  await server.listen();
  browser = await chromium.launch({
    executablePath:
      process.env.TEST_BROWSER
      || process.env.CHROMIUM_PATH
      || (existsSync("/usr/bin/chromium") ? "/usr/bin/chromium" : winBrowser),
  });
  const page = await browser.newPage({ viewport: { width: 1280, height: 840 } });
  await page.route("**/*", r => (new URL(r.request().url()).hostname === "127.0.0.1" ? r.continue() : r.abort()));
  await page.exposeFunction("nativeBotStore", store.run);
  await page.addInitScript(nativeFixture);
  await page.addInitScript(() => {
    window.__NOVA_BOT_RETRY_POLICY__ = {
      maxRetries: 2,
      baseDelayMs: 120,
      maxDelayMs: 300,
      backoffFactor: 2,
      jitterRatio: 0,
    };
  });
  await page.goto(server.resolvedUrls.local[0], { waitUntil: "domcontentloaded", timeout: 60000 });

  await page.evaluate(async () => {
    const api = window.__TAURI_INTERNALS__;
    const base = api.invoke;
    const brains = new Map();
    window.brainAttemptsByInput = {};
    window.workCreateAttempts = {};
    window.observedRetryPhases = [];
    window.rollbackCalls = [];
    window.summarizeCalls = [];
    window.brainThreadCreateCount = 0;

    const rt = await import("/src/bots/runtime.ts");
    const pollTimer = window.setInterval(() => {
      for (const b of rt.bots()) {
        const live = rt.getBotLive(b.id);
        if (live?.phase && /正在自动重试/.test(live.phase)) {
          if (window.observedRetryPhases.at(-1) !== live.phase) {
            window.observedRetryPhases.push(live.phase);
          }
        }
      }
    }, 20);
    window.__stopRetryObserver = () => window.clearInterval(pollTimer);

    api.invoke = async (cmd, a = {}) => {
      if (cmd === "create_thread" && a.botBrain) {
        window.brainThreadCreateCount++;
        const t = { ...await base(cmd, a), id: crypto.randomUUID(), botBrain: true, items: [], running: false };
        brains.set(t.id, t);
        return structuredClone(t);
      }
      if (cmd === "bot_brain_turn" && window.blackoutBrainTurnForThread === a.threadId) {
        throw new Error("读取对话超时");
      }
      if (cmd === "bot_rollback_brain_turn" && window.failBrainRollbackForThread === a.threadId) {
        throw new Error("回滚对话超时");
      }
      if (cmd === "get_thread" && brains.has(a.threadId)) {
        return structuredClone(brains.get(a.threadId));
      }
      if (cmd === "cancel_turn" && brains.has(a.threadId)) {
        const t = brains.get(a.threadId);
        t.running = false;
        return;
      }
      if (cmd === "bot_rollback_brain_turn" && brains.has(a.threadId)) {
        window.rollbackCalls.push(structuredClone(a));
        const t = brains.get(a.threadId);
        const after = Number(a.afterItemId || 0);
        t.items = t.items.filter(i => i.id <= after);
        t.running = false;
        return;
      }
      if (cmd === "personal_bot_summarize") {
        window.summarizeCalls.push(structuredClone(a));
      }
      if (cmd === "send_prompt" && brains.has(a.threadId)) {
        const t = brains.get(a.threadId);
        const input = a.text.slice(a.text.lastIndexOf("【用户消息】")).split("\n").at(-1);
        const count = (window.brainAttemptsByInput[input] || 0) + 1;
        window.brainAttemptsByInput[input] = count;

        const appendToBrain = updater => {
          const nextId = () => t.items.reduce((m, i) => Math.max(m, i.id), 0) + 1;
          const push = item => t.items.push({ id: nextId(), ts: Date.now(), ...item });
          push({ type: "user", text: a.text });
          updater(push);
          t.running = false;
        };

        if (input === "偶发超时后帮我检查配置") {
          if (count <= 2) {
            appendToBrain(push => {
              push({
                type: "system",
                level: "error",
                text: "Lyra 请求失败：Lyra provider 请求失败：Bot 对话超时，请重试",
              });
              push({ type: "turn", stopReason: "error" });
            });
            return;
          }
          appendToBrain(push => {
            push({
              type: "tool",
              kind: "bot_dispatch",
              status: "completed",
              rawInput: {
                action: "start",
                title: "检查配置项",
                step_title: "核查项目配置",
                reply: "好的，这就安排工作会话检查配置。",
              },
            });
            push({ type: "turn", stopReason: "bot_handoff" });
          });
          return;
        }

        if (input === "一直超时直到超过上限") {
          appendToBrain(push => {
            push({
              type: "system",
              level: "error",
              text: "Lyra 请求失败：Lyra provider 请求失败：Bot 对话超时，请重试",
            });
            push({ type: "turn", stopReason: "error" });
          });
          return;
        }

        if (input === "测试不存在的模型404") {
          appendToBrain(push => {
            push({
              type: "system",
              level: "error",
              text: 'Lyra 请求失败：Lyra provider 请求失败：HTTP 404 Not Found：{"error":{"code":"model_not_found","message":"Upstream request failed: model not found"}}',
            });
            push({ type: "turn", stopReason: "error" });
          });
          return;
        }

        if (input === "测试鉴权失败401") {
          appendToBrain(push => {
            push({
              type: "system",
              level: "error",
              text: "Lyra 请求失败：Lyra provider 请求失败：HTTP 401 Unauthorized",
            });
            push({ type: "turn", stopReason: "error" });
          });
          return;
        }

        if (input === "工作会话已创建但响应超时" || input === "工作会话创建前连接闪断") {
          appendToBrain(push => {
            push({
              type: "tool",
              kind: "bot_dispatch",
              status: "completed",
              rawInput: {
                action: "start",
                title: input,
                step_title: input,
                prompt: "持续运行，" + input,
                reply: "开始执行 " + input,
              },
            });
            push({ type: "turn", stopReason: "bot_handoff" });
          });
          return;
        }

        if (input === "场景的轻量模型给我改成kimi k3.2-flash") {
          appendToBrain(push => {
            push({
              type: "tool",
              kind: "nova_control",
              title: "Lyra / nova_control",
              status: "completed",
              rawInput: { action: "settings_update", scene: "lightweight", model: "kimi k3.2-flash" },
              rawOutput: {
                content: [{
                  type: "text",
                  text: JSON.stringify({
                    ok: true,
                    changed: true,
                    scene: "lightweight",
                    sceneLabel: "轻量化",
                    primaryModel: "梦嘉/kimi-k3.2-flash",
                    models: ["梦嘉/kimi-k3.2-flash"],
                  }),
                }],
              },
            });
            push({
              type: "assistant",
              text: "已将 Nova 的轻量化场景主模型改为 梦嘉/kimi-k3.2-flash，原有备用模型保持不变。",
            });
            push({ type: "turn", stopReason: "end_turn" });
          });
          return;
        }

        if (input === "改场景后尾轮流式断开") {
          appendToBrain(push => {
            push({
              type: "tool",
              kind: "nova_control",
              title: "Lyra / nova_control",
              status: "completed",
              rawInput: { action: "settings_update", scene: "lightweight", model: "kimi k3.2-flash" },
              rawOutput: {
                content: [{
                  type: "text",
                  text: JSON.stringify({
                    ok: true,
                    changed: true,
                    scene: "lightweight",
                    sceneLabel: "轻量化",
                    primaryModel: "梦嘉/kimi-k3.2-flash",
                    models: ["梦嘉/kimi-k3.2-flash"],
                  }),
                }],
              },
            });
            // Truncated partial assistant text before SSE dropped must NOT overwrite structured receipt!
            push({
              type: "assistant",
              text: "已将 Nova 的轻量化……",
            });
            push({
              type: "system",
              level: "error",
              text: "Lyra 请求失败：Lyra provider SSE 连续 90s 无数据",
            });
            push({ type: "turn", stopReason: "error" });
          });
          return;
        }

        if (input === "后端已完成写入但快照与回滚均超时") {
          appendToBrain(push => {
            push({
              type: "tool",
              kind: "nova_control",
              title: "Lyra / nova_control",
              status: "completed",
              rawInput: { action: "team_skill_save", name: "critical-skill" },
              rawOutput: { ok: true, name: "critical-skill" },
            });
            push({ type: "turn", stopReason: "end_turn" });
          });
          // Simulate total IPC blackout right after prompt submission so frontend NEVER sees ToolItem
          // and rollback IPC ALSO times out: must abort without creating a fresh brain thread!
          window.blackoutBrainTurnForThread = a.threadId;
          window.failBrainRollbackForThread = a.threadId;
          throw new Error("Lyra 请求失败：Lyra provider 请求失败：Bot 对话超时，请重试");
        }
      }

      if (cmd === "create_thread" && a.botLink) {
        const reqId = a.botLink.requestId;
        const attempt = (window.workCreateAttempts[reqId] || 0) + 1;
        window.workCreateAttempts[reqId] = attempt;

        if (window.workLaunchMode === "created_then_timeout" && attempt === 1) {
          // Simulate backend having created & started the work session right before IPC timed out!
          const created = await base(cmd, { ...a, text: "持续运行，后台实际已启动" });
          void created;
          throw new Error("请求失败：响应超时");
        }
        if (window.workLaunchMode === "uncreated_transient_fail" && attempt === 1) {
          // Simulate connection failure BEFORE session record was created in backend store.
          throw new Error("请求失败：connection reset by peer");
        }
      }

      return base(cmd, a);
    };
  });

  const botId = await page.evaluate(async () => {
    const rt = await import("/src/bots/runtime.ts");
    const id = await rt.prepareBotCreate();
    await rt.createBot("重试验证管家", id);
    await rt.saveBot(
      {
        name: "重试验证管家",
        remember: false,
        profile: {
          cwd: "/synthetic",
          freshScratch: false,
          roam: null,
          quote: "",
          agentKind: "lyra",
          model: "test/worker",
          mode: "build",
          reasoningEffort: "",
        },
      },
      id,
      rt.bots().find(b => b.id === id).revision,
    );
    rt.select(id);
    return id;
  });

  const composer = page.getByLabel("Bot 消息", { exact: true });
  const history = page.locator(".bot-panel .bot-history");

  // 1) Transient timeout x2 -> succeeds on retry #2, shows live retry status, dispatches work ONCE.
  await composer.fill("偶发超时后帮我检查配置");
  await composer.press("Enter");
  await history.getByText(/已完成交付/).last().waitFor({ timeout: 10000 });

  const case1 = await page.evaluate(id => {
    const bot = JSON.parse(JSON.stringify(
      window.__NOVA_TEST_BOT__ || null,
    ));
    void bot;
    return {
      attempts: window.brainAttemptsByInput["偶发超时后帮我检查配置"],
      phases: [...window.observedRetryPhases],
      rollbacks: window.rollbackCalls.length,
      workCreates: window.calls.filter(c => c.cmd === "create_thread" && c.botLink).length,
      hasPrematureFailure: document.querySelector(".bot-panel .bot-history")?.innerText.includes("未派发工作") ?? false,
      botId: id,
    };
  }, botId);
  assert.equal(case1.attempts, 3, "initial + 2 retries");
  assert.ok(case1.phases.some(p => /正在自动重试/.test(p)), "must expose live retrying phase during retry");
  assert.equal(case1.rollbacks, 2, "must roll back failed brain turn before each retry");
  assert.equal(case1.workCreates, 1, "must create and dispatch work session exactly once");
  assert.equal(case1.hasPrematureFailure, false, "must not emit premature failure notice when retry succeeds");

  // 2) Exceeds maxRetries -> shows final error message + "重新填入原消息".
  await composer.fill("一直超时直到超过上限");
  await composer.press("Enter");
  await history.getByText(/Bot 对话超时，请重试。未派发工作。/).last().waitFor({ timeout: 10000 });
  await history.getByRole("button", { name: "重新填入原消息" }).last().waitFor();
  assert.equal(
    await page.evaluate(() => window.brainAttemptsByInput["一直超时直到超过上限"]),
    3,
    "1 initial + 2 configured maxRetries",
  );

  // 3) HTTP 404 model_not_found & HTTP 401 -> 0 retries, immediate error report.
  await composer.fill("测试不存在的模型404");
  await composer.press("Enter");
  await history.getByText(/HTTP 404 Not Found[\s\S]*未派发工作。/).last().waitFor({ timeout: 5000 });
  assert.equal(
    await page.evaluate(() => window.brainAttemptsByInput["测试不存在的模型404"]),
    1,
    "HTTP 404 model_not_found must not retry",
  );

  await composer.fill("测试鉴权失败401");
  await composer.press("Enter");
  await history.getByText(/HTTP 401 Unauthorized。未派发工作。/).last().waitFor({ timeout: 5000 });
  assert.equal(
    await page.evaluate(() => window.brainAttemptsByInput["测试鉴权失败401"]),
    1,
    "HTTP 401 must not retry",
  );

  // 4a) Anti-duplicate dispatch: work session was already created & running when create_thread timed out.
  await page.evaluate(() => { window.workLaunchMode = "created_then_timeout"; });
  await composer.fill("工作会话已创建但响应超时");
  await composer.press("Enter");
  await history.getByText(/开始执行 工作会话已创建但响应超时/).last().waitFor({ timeout: 8000 });
  const case4a = await page.evaluate(async id => {
    const rt = await import("/src/bots/runtime.ts");
    const b = rt.bots().find(x => x.id === id);
    const t = b.tasks.find(x => x.title === "工作会话已创建但响应超时");
    return {
      attempts: window.workCreateAttempts[t.id],
      phase: t.phase,
      linked: t.linked,
      matchingTasks: b.tasks.filter(x => x.title === "工作会话已创建但响应超时").length,
    };
  }, botId);
  assert.equal(case4a.attempts, 1, "must NOT call create_thread again once status probe sees running session");
  assert.equal(case4a.linked, true);
  assert.equal(case4a.phase, "running");
  assert.equal(case4a.matchingTasks, 1);

  // 4b) Work session failed transiently BEFORE creation (status probe === null) -> safely retries & creates 1 session.
  await page.evaluate(() => { window.workLaunchMode = "uncreated_transient_fail"; });
  await composer.fill("工作会话创建前连接闪断");
  await composer.press("Enter");
  await history.getByText(/开始执行 工作会话创建前连接闪断/).last().waitFor({ timeout: 8000 });
  const case4b = await page.evaluate(async id => {
    const rt = await import("/src/bots/runtime.ts");
    const b = rt.bots().find(x => x.id === id);
    const t = b.tasks.find(x => x.title === "工作会话创建前连接闪断");
    const mockThreads = JSON.parse(sessionStorage.getItem("mock-work") || "[]");
    return {
      attempts: window.workCreateAttempts[t.id],
      linked: t.linked,
      matchingThreads: mockThreads.filter(th => th.id === t.id).length,
    };
  }, botId);
  assert.equal(case4b.attempts, 2, "must retry startNewSession when status probe confirms uncreated");
  assert.equal(case4b.linked, true);
  assert.equal(case4b.matchingThreads, 1, "must create only one backend thread");

  // 5a) Direct nova_control setting update while live project tasks exist:
  //     no new work task, no topicTask hijacking, no followUps, no memory extraction.
  await page.evaluate(async id => {
    const rt = await import("/src/bots/runtime.ts");
    const cur = rt.bots().find(x => x.id === id);
    await rt.saveBot(
      { name: cur.name, remember: true, profile: cur.profile },
      id,
      cur.revision,
    );
    window.summarizeCalls = [];
  }, botId);
  const { priorTaskCount, priorFollowUps } = await page.evaluate(async id => {
    const rt = await import("/src/bots/runtime.ts");
    const b = rt.bots().find(x => x.id === id);
    return {
      priorTaskCount: b.tasks.length,
      priorFollowUps: structuredClone(b.followUps ?? []),
    };
  }, botId);
  const priorRollbacks = await page.evaluate(() => window.rollbackCalls.length);

  await composer.fill("场景的轻量模型给我改成kimi k3.2-flash");
  await composer.press("Enter");
  await history.getByText(/已将 Nova 的轻量化场景主模型改为 梦嘉\/kimi-k3\.2-flash/).last().waitFor({ timeout: 8000 });
  const case5a = await page.evaluate(async id => {
    const rt = await import("/src/bots/runtime.ts");
    const b = rt.bots().find(x => x.id === id);
    const tailLines = b.lines.slice(-2);
    return {
      taskCount: b.tasks.length,
      followUps: b.followUps ?? [],
      memoryCount: b.memory.length,
      summarizeCount: window.summarizeCalls.length,
      tailTopicTasks: tailLines.map(l => l.topicTask ?? null),
    };
  }, botId);
  assert.equal(case5a.taskCount, priorTaskCount, "nova_control turn must not dispatch a work task");
  assert.deepEqual(
    case5a.followUps,
    priorFollowUps,
    "completed nova_control turn must neither create a new followUp nor wipe unrelated followUps",
  );
  assert.equal(case5a.memoryCount, 0, "must not learn scene setting as executor memory");
  assert.equal(case5a.summarizeCount, 0, "must skip auto memory extraction after nova_control");
  assert.deepEqual(case5a.tailTopicTasks, [null, null], "must not bind self-control turn to active project task");

  // 5b) Trailing stream error after completed nova_control write harvests safe receipt without rollback or replay.
  await composer.fill("改场景后尾轮流式断开");
  await composer.press("Enter");
  await history.getByText(/已将 Nova 的「轻量化」场景主模型更新为 梦嘉\/kimi-k3\.2-flash/).last().waitFor({ timeout: 8000 });
  const case5b = await page.evaluate(async id => {
    const rt = await import("/src/bots/runtime.ts");
    const b = rt.bots().find(x => x.id === id);
    return {
      attempts: window.brainAttemptsByInput["改场景后尾轮流式断开"],
      rollbacks: window.rollbackCalls.length,
      followUps: b.followUps ?? [],
    };
  }, botId);
  assert.equal(case5b.attempts, 1, "completed nova_control write must never replay on trailing stream error");
  assert.equal(case5b.rollbacks, priorRollbacks, "must not call bot_rollback_brain_turn after completed write");
  assert.deepEqual(case5b.followUps, priorFollowUps, "recovered write receipt must not be recorded as unresolved followUp");

  // 5c) Backend completed write, frontend never observed ToolItem, and both bot_brain_turn &
  //     bot_rollback_brain_turn IPC time out: must abort after 1 attempt without creating a fresh brain thread!
  const threadsBefore5c = await page.evaluate(() => window.brainThreadCreateCount);
  await composer.fill("后端已完成写入但快照与回滚均超时");
  await composer.press("Enter");
  await history.getByText(/未能确认上一轮操作状态，为避免重复执行未自动重试/).last().waitFor({ timeout: 10000 });
  const case5c = await page.evaluate(() => {
    window.blackoutBrainTurnForThread = undefined;
    window.failBrainRollbackForThread = undefined;
    return {
      attempts: window.brainAttemptsByInput["后端已完成写入但快照与回滚均超时"],
      brainThreads: window.brainThreadCreateCount,
    };
  });
  assert.equal(case5c.attempts, 1, "unconfirmed turn with failed rollback must NOT replay prompt");
  assert.equal(case5c.brainThreads, threadsBefore5c, "must NOT spawn a fresh brain thread to replay unconfirmed turn");

  await page.evaluate(() => window.__stopRetryObserver?.());
} finally {
  await browser?.close();
  await server.close();
}
