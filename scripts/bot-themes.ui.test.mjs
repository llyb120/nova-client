import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";

const server = await createServer({ logLevel: "error", server: { host: "127.0.0.1", port: 5218, strictPort: false } });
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
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  await page.goto(server.resolvedUrls.local[0], { waitUntil: "domcontentloaded" });
  await page.waitForFunction(async () => !!(await import("/src/store.ts")).state.settings);
  const themes = await page.evaluate(async () => {
    const rt = await import("/src/bots/runtime.ts");
    const id = crypto.randomUUID(), now = Date.now();
    await rt.createBot("小星", id);
    const { lines, ...body } = structuredClone(rt.bots().find(b => b.id === id));
    const expected = body.revision++;
    body.brain = { mode: "lyra", profile: { model: "test/deepseek-v4.1-flash/variant/high", agentKind: "lyra" } };
    for (const [title, request, phase, response] of [
      ["交付版本预览", "上次的预览功能做完了吗？", "interrupted", "暂时没查到完成记录，可以打开工作会话核对进度。"],
      ["统计今日提交量", "帮我看一下今天的代码提交量", "done", "Nova 和 Vega 今天共提交了 **18 次**，新增 438 行，删除 96 行。"],
      ["检查工作区", "那 Nova 还有未提交的改动吗？", "done", "有，`develop` 分支有 **3 个文件**尚未提交。\n\n主要是侧栏布局和输入框的样式调整。"],
    ]) {
      const key = crypto.randomUUID(), at = now - (3 - body.tasks.length) * 60000;
      body.tasks.push({ id: key, request: key, title, phase, target: { agentKind: "lyra", model: "test/light" },
        after: 0, started: at - 5000, linked: true, matter: { id: key, title }, completedAt: at, updates: [{ at, stage: phase, text: response }] });
      lines.push({ id: key, role: "user", text: request, topicTask: key },
        { id: crypto.randomUUID(), role: "assistant", task: key, workUpdate: phase, text: title + " · " + (phase === "done" ? "完成" : "已中断") + "\n" + response });
    }
    await window.nativeBotStore({ kind: "commit", id, expected, body, changes: [], wake: false, append: lines });
    rt.select(id);
    return (await import("/src/themes.ts")).THEMES.map(t => t.id);
  });
  const panel = page.locator(".bot-panel:visible").first();
  await panel.locator(".bot-assistant").first().waitFor();
  const draft = panel.locator(".bot-composer textarea");
  await draft.fill("只看侧栏相关的改动");
  const switchTo = theme => page.evaluate(async t => {
    const { setTheme, setState } = await import("/src/store.ts");
    if (t.startsWith("nyanko-")) {
      // Render the two restricted palettes in the synthetic fixture without an account.
      setState(s => { s.theme = t; });
      document.documentElement.dataset.theme = t;
    } else setTheme(t);
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  }, theme);
  const checkLayout = async label => {
    const overflow = await panel.evaluate(el => [el, ...el.querySelectorAll(
      ".bot-tracker-scroll,.bot-history,.bot-profile-tabs,.bot-header,.bot-composer,.bot-form,.bot-mobile-switcher",
    )].filter(e => e.scrollWidth > e.clientWidth + 1).map(e => e.className));
    assert.deepEqual(overflow, [], label);
  };
  const paint = node => node.evaluate(el => {
    const s = getComputedStyle(el);
    return [s.color, s.backgroundColor, s.backgroundImage];
  });
  for (const theme of themes) {
    await switchTo(theme);
    const look = await panel.evaluate(el => {
      // Resolve gradients, translucency and per-model overrides in the same CSS scope.
      const probe = document.createElement("div");
      probe.style.cssText = "position:absolute;background:var(--bubble-bg);border:1px solid var(--bubble-border);color:var(--text)";
      el.append(probe);
      const bubble = node => {
        const s = getComputedStyle(node);
        return [s.backgroundColor, s.backgroundImage, s.borderTopColor, s.color];
      };
      const surface = bubble(el.querySelector(".bot-user")), expected = bubble(probe);
      const reference = document.createElement("button");
      reference.className = "composer-btn send";
      probe.append(reference);
      if (document.documentElement.dataset.theme === "shinjuku") {
        reference.style.cssText = "color:var(--on-accent);background:var(--accent)";
      }
      const send = node => {
        const s = getComputedStyle(node);
        return [s.backgroundColor, s.backgroundImage, s.color];
      };
      const button = send(el.querySelector(".bot-send-btn")), native = send(reference);
      probe.remove();
      return { theme: document.documentElement.dataset.theme, surface, expected, button, native };
    });
    assert.equal(look.theme, theme);
    assert.deepEqual(look.surface, look.expected, theme + " user bubble");
    assert.deepEqual(look.button, look.native, theme + " send button");
    assert.notDeepEqual(await paint(panel.locator(".bot-assistant[data-work-status=error] .bot-notice-badge")),
      await paint(panel.locator(".bot-assistant[data-work-status=done] .bot-notice-badge").first()), theme + " receipts");
    await checkLayout(theme);
  }
  await switchTo("shinjuku");
  const send = panel.locator(".bot-send-btn"), user = panel.locator(".bot-user").first();
  const before = await paint(send), bubble = await paint(user);
  const rootAccent = () => page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue("--accent"));
  const original = await rootAccent();
  await page.evaluate(async () => {
    const rt = await import("/src/bots/runtime.ts");
    const b = rt.bots()[0];
    await rt.saveBot({ name: b.name, remember: b.remember, brain: { mode: "lyra", profile: { model: "test/claude" } } }, b.id, b.revision);
  });
  await panel.locator(".bot-brain-badge", { hasText: "claude" }).waitFor();
  assert.notDeepEqual(await paint(send), before);
  assert.notDeepEqual(await paint(user), bubble);
  assert.equal(await rootAccent(), original, "changing the Bot must not recolour the workspace");
  await switchTo("steins-gate");
  assert.equal(await panel.evaluate(el => getComputedStyle(el).getPropertyValue("--accent")), await rootAccent());
  await page.evaluate(async () => {
    const t = await window.__TAURI_INTERNALS__.invoke("create_thread", { model: "test/manual", cwd: "/synthetic" });
    await (await import("/src/store.ts")).refreshThreads();
    await (await import("/src/sessionTabsStore.ts")).activateTab(t.id);
  });
  await page.locator(".bot-panel:not(.is-full-stage)").waitFor();
  for (const tab of ["记忆", "自定义", "活动"]) {
    await panel.getByRole("tab", { name: new RegExp(tab) }).click();
    await checkLayout("split pane " + tab);
  }
  await page.setViewportSize({ width: 390, height: 844 });
  await switchTo("fate-jeanne");
  await checkLayout("mobile");
  await page.setViewportSize({ width: 320, height: 680 });
  await checkLayout("narrow mobile");
  assert.ok((await panel.locator(".bot-mobile-switcher select").boundingBox()).width >= 48);
  await panel.locator(".bot-matters-trigger").click();
  await panel.locator(".bot-tracker").waitFor();
  await switchTo("fate-jeanne-alter");
  await checkLayout("mobile drawer");
  assert.equal(await draft.inputValue(), "只看侧栏相关的改动");
  assert.deepEqual(errors, []);
  console.log(`Bot themes: ${themes.length} palettes, brain switch, split view and mobile drawer passed`);
} finally {
  await browser?.close();
  store.close();
  await server.close();
}
