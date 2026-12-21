import { chromium } from "playwright-core";
import { createServer } from "vite";
import assert from "node:assert/strict";
import { writeFile, rm } from "node:fs/promises";

// Real desktop components and IPC envelopes. No credentials or real dialog.
const name = "vega-check-" + process.pid;
let browser, server;
try {
  await writeFile(
    name + ".html",
    '<meta charset=utf-8><div id="root"></div><script type=module src="/' + name + '.tsx"></script>',
  );
  await writeFile(
    name + ".tsx",
    [
      'import {render} from "@solidjs/web";',
      'import {VegaHandoff} from "./src/components/VegaHandoff";',
      'import "./src/app.css";',
      'import {trackVegaAvailability} from "./src/vegaAvailability";',
      'render(()=>{trackVegaAvailability();return <><VegaHandoff source="src"/><VegaHandoff project="/work"/></>},document.querySelector("#root"));',
    ].join("\n"),
  );
  server = await createServer({
    server: { port: 0, host: "127.0.0.1", strictPort: false },
    optimizeDeps: { entries: [name + ".html"] },
  });
  await server.listen();
  browser = await chromium.launch({ executablePath: process.env.TEST_BROWSER || undefined });
  const page = await browser.newPage();
  page.setDefaultTimeout(10000);
  page.on("pageerror", (e) => console.error(e));
  page.on("console", (m) => {
    if (m.type() === "error") console.error(m.text());
  });
  await page.addInitScript(() => {
    window.calls = [];
    window.accept = false;
    window.configured = false;
    const callbacks = [];
    // Preserve Tauri's event shape so the test can deliver the real save event.
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
      transformCallback: (cb) => callbacks.push(cb) - 1,
      invoke: async (cmd, args) => {
        if (cmd === "plugin:event|listen" && args.event === "lyra:config-changed") {
          window.configSaved = () => callbacks[args.handler]({ event: args.event, payload: {} });
          return args.handler;
        }
        if (cmd === "plugin:dialog|message") return window.accept ? "Ok" : "Cancel";
        if (cmd !== "vega_action") return;
        window.calls.push(args);
        switch (args.op) {
          case "available": return window.configured;
          case "poll": return null;
          case "options":
            return {
              servers: ["vega"],
              model: "provider/small",
              links: [
                { source: "src", id: "persist", taskId: "task42", state: "reported", result: "部分交付 · Android 未验证" },
              ],
            };
          case "targets":
            return { endpoint: "endpoint", targets: [{ id: "emp1", name: "V", type: "employee" }] };
          case "tasks":
            return { tasks: [{ taskId: "pickup", title: "实机收尾", status: "waiting" }] };
          case "preview":
            return {
              taskId: "pickup",
              repo: "example",
              sha: "c".repeat(40),
              files: ["sample.txt"],
              bytes: 10,
              digest: "d",
              evidence: [],
              remaining: ["登录"],
              unverified: ["GUI"],
            };
          case "draft":
            return {
              checks: ["npm test"],
              stage: "stage1",
              criteria: "两个条件",
              before: {
                repo: "example",
                head: "c".repeat(40),
                cwd: "/work",
                files: [
                  { path: "sample.txt", allowed: true, diff: "delta" },
                  { path: ".env", allowed: false },
                ],
              },
            };
          case "log":
            return "vega.json";
          case "verify":
          case "take":
            throw new Error("test stop · " + args.op);
          default:
            throw Error("unexpected action " + args.op);
        }
      },
    };
  });
  await page.goto(server.resolvedUrls.local[0] + name + ".html");
  const click = (name) => page.getByRole("button", { name, exact: true }).click();
  const dialog = page.getByRole("dialog");
  const bot = () => dialog.locator("select").nth(1).selectOption("emp1");
  await page.waitForFunction(() => window.calls.some(c => c.op === "available"));
  const triggers = page.locator(".vega-trigger");
  assert.equal(await triggers.count(), 0);
  assert.deepEqual(await page.evaluate(() => [...new Set(window.calls.map(c => c.op))]), ["available"]);
  await page.evaluate(() => { window.configured = true; window.configSaved(); });
  await triggers.first().waitFor();
  assert.equal(await triggers.count(), 2);
  assert.equal(await page.evaluate(() => window.calls.filter(c => c.op === "poll").length), 1);
  assert.equal(await page.evaluate(() => window.calls.some(c => c.op === "targets")), false);
  await click("交给 Vega 验证");
  await dialog.getByText(/provider\/small/).waitFor();
  await dialog.locator("summary").first().click();
  await dialog.getByText(/Android 未验证/).waitFor();
  await click("下载验证日志");
  await bot();
  await dialog.locator("textarea").fill("条件");
  await click("新建 Stage 并整理清单");
  await dialog.getByText(/sample\.txt/).waitFor();
  assert.equal(await dialog.getByRole("checkbox").last().isDisabled(), true);
  await dialog.getByRole("checkbox").first().check();
  await dialog.locator("input[type=text],input:not([type])").last().fill("fix selected");
  await click("确认提交、推送并送验");
  assert.equal(await page.evaluate(() => window.calls.some((a) => a.op === "verify")), false);
  await page.evaluate(() => (window.accept = true));
  await click("确认提交、推送并送验");
  await dialog.getByText(/test stop · verify/).waitFor();
  await click("取消");
  for (const i of [0, 1]) {
    await click("从 Vega 接回");
    await bot();
    await dialog.locator("select").last().selectOption("pickup");
    await dialog.getByText(/GUI/).waitFor();
    assert.equal(await dialog.getByRole("button", { name: "确认接回" }).isDisabled(), true);
    await dialog.getByRole("radio").nth(i).check();
    await click("确认接回");
    await dialog.getByText(/test stop · take/).waitFor();
    await click("取消");
  }
  const calls = await page.evaluate(() => window.calls);
  const sent = calls.filter((c) => c.op === "verify").map((c) => c.input);
  assert.deepEqual(sent, [
    {
      server: "vega",
      target: "emp1",
      endpoint: "endpoint",
      source: "src",
      criteria: "两个条件",
      stage: "stage1",
      ref: "refs/heads/nova/verify-stage1",
      message: "fix selected",
      selected: ["sample.txt"],
    },
  ]);
  assert.deepEqual(
    calls.filter((c) => c.op === "take").map((c) => [c.input.cwd, c.input.worktree]),
    [
      ["/work", true],
      ["/work", false],
    ],
  );
  assert.equal(calls.find((c) => c.op === "log").input.id, "persist");
  await click("从 Vega 接回");
  await dialog.waitFor();
  await page.evaluate(() => { window.configured = false; window.configSaved(); });
  await triggers.first().waitFor({state: "detached"});
  assert.equal(await dialog.count(), 0);
  await page.evaluate(() => { window.configured = true; window.dispatchEvent(new Event("focus")); });
  await triggers.first().waitFor();
  assert.equal(await dialog.count(), 0);
  // Non-Tauri web has neither controls nor availability/poll traffic.
  await page.addInitScript(() => { Object.defineProperty(window, "__TAURI_INTERNALS__", {get:()=>undefined, set:()=>{}, configurable:true}); });
  await page.reload();
  await page.waitForLoadState("networkidle");
  assert.equal(await triggers.count(), 0);
  assert.deepEqual(await page.evaluate(() => window.calls), []);
  console.log("Vega desktop UI, config changes and web exclusion passed");
} finally {
  await browser?.close();
  await server?.close();
  for (const ext of ["html", "tsx"]) await rm(name + "." + ext, { force: true });
}
