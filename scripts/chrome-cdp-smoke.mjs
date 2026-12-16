// Render the real Solid settings control in Chromium with a mock Tauri command.
// The separate Rust test uses the actual browser_* tools and CDP socket.
import assert from "node:assert/strict";
import { writeFile, unlink } from "node:fs/promises";
import { createServer } from "vite";
import { chromium } from "playwright-core";

const name = `chrome-cdp-check-${process.pid}`;
let server, browser;
try {
  await writeFile(`${name}.html`, `<!doctype html><meta charset="utf-8"><div id="root"></div><script type="module" src="/${name}.tsx"></script>`);
  await writeFile(`${name}.tsx`, `
    import { render } from "@solidjs/web";
    import { ChromeCdpConnection } from "./src/components/ChromeCdpConnection";
    import "./src/app.css";
    render(() => <ChromeCdpConnection onGuide={async () => { window.guided = true; }} />, document.getElementById("root"));
  `);
  server = await createServer({
    optimizeDeps: { entries: [`${name}.html`] },
    server: { host: "127.0.0.1", port: 5199, strictPort: false },
  });
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.NOVA_CHROME_BIN || "/usr/bin/chromium",
    chromiumSandbox: true,
    args: ["--disable-extensions", "--disable-background-networking"],
  });
  const page = await browser.newPage();
  page.setDefaultTimeout(9000);
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  await page.addInitScript(() => {
    window.calls = [];
    let browsers = [], loginSyncId = null;
    window.__TAURI_INTERNALS__ = {
      async invoke(command, { operation, args } = {}) {
        if (command !== "chrome_cdp_connection") return;
        window.calls.push({ operation, args });
        if (operation === "cdp_connect") {
          if (args.source === "manual") throw new Error("模拟拒绝");
          browsers.push({ id: args.source, name: args.name || args.source, allowPrivate: args.allowPrivate });
        }
        if (operation === "cdp_disconnect") browsers = browsers.filter(b => b.id !== args.id);
        if (operation === "cdp_sync_login") loginSyncId = args.id;
        if (operation === "cdp_stop_sync" || (operation === "cdp_disconnect" && loginSyncId === args.id)) loginSyncId = null;
        if (operation === "cdp_select") browsers.sort((a,b) => (a.id === args.id) - (b.id === args.id));
        const groups = operation === "cdp_tabs" ? [{ name: "Second", tabs: [{ tag: "CD-1234-1", title: "Example" }] }] : undefined;
        return { loginSyncId, connected: !!browsers.length, cdpConnected: !!browsers.length, primary: browsers.at(-1)?.id, browsers: [...browsers], groups };
      },
    };
  });
  await page.goto(server.resolvedUrls.local[0] + name + ".html");
  const selector = page.getByLabel("调试浏览器");
  const click = name => page.getByRole("button", { name, exact: true }).click();
  const calls = () => page.evaluate(() => window.calls);
  await page.getByText("仅无头模式", { exact: true }).waitFor();
  await click("用剑来打开调试设置");
  assert.equal(await page.evaluate(() => window.guided), true);
  await selector.selectOption("chromium");
  assert.deepEqual(await calls(), [{ operation: "cdp_status", args: {} }]);
  await page.getByLabel("连接名称").fill("First");
  await page.getByRole("checkbox").check();
  await click("连接 CDP");
  await page.getByText("已直连", { exact: true }).waitFor();
  assert.equal(await page.getByRole("checkbox").isChecked(), false);
  await page.getByText("可新建无痕窗口", { exact: true }).waitFor();
  await selector.selectOption("chrome");
  await page.getByLabel("连接名称").fill("Second");
  await click("连接其他实例");
  await page.getByRole("button", { name: "同步登录态" }).first().click();
  await page.getByText("登录态同步中", {exact: true}).waitFor();
  assert.equal(await page.getByRole("button", {name:"同步登录态"}).isDisabled(), true);
  await click("设为默认");
  await click("停止同步");
  assert.equal(await page.getByRole("button", { name:"同步登录态" }).count(), 2);
  await click("查看标签");
  await page.getByText("Example").waitFor();
  await click("定位");
  await page.getByRole("button", { name: "断开 CDP" }).first().click();
  await click("断开 CDP");
  await selector.selectOption("manual");
  const input = page.getByLabel("本机 CDP WebSocket 地址");
  const address = "ws://127.0.0.1:12345/devtools/browser/fixture";
  await input.fill(address);
  await click("刷新状态");
  assert.equal(await input.inputValue(), address);
  await click("连接 CDP");
  await page.getByRole("alert").waitFor();
  assert.equal(await input.inputValue(), "");
  const ops = (await calls()).filter(c => c.operation !== "cdp_status");
  assert.deepEqual(ops, [
    { operation: "cdp_connect", args: { source: "chromium", endpoint: undefined, name: "First", allowPrivate: true } },
    { operation: "cdp_connect", args: { source: "chrome", endpoint: undefined, name: "Second", allowPrivate: false } },
    { operation: "cdp_sync_login", args: { id: "chromium" } },
    { operation: "cdp_select", args: { id: "chromium" } },
    { operation: "cdp_stop_sync", args: { id: "chromium" } },
    { operation: "cdp_tabs", args: {} },
    { operation: "cdp_focus", args: { tab: "CD-1234-1" } },
    { operation: "cdp_disconnect", args: { id: "chrome" } },
    { operation: "cdp_disconnect", args: { id: "chromium" } },
    { operation: "cdp_connect", args: { source: "manual", endpoint: address, name: "", allowPrivate: false } },
  ]);
  assert.deepEqual(errors, []);
  console.log("Chrome CDP settings passed with mocked IPC");
} finally {
  await browser?.close();
  await server?.close();
  await Promise.all(["html", "tsx"].map(ext => unlink(`${name}.${ext}`).catch(() => {})));
}
