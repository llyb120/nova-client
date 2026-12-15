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
    render(() => <ChromeCdpConnection />, document.getElementById("root"));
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
    let connected = false;
    window.__TAURI_INTERNALS__ = {
      async invoke(command, { operation, args } = {}) {
        if (command !== "chrome_cdp_connection") return;
        window.calls.push({ operation, args });
        if (operation === "cdp_connect") {
          if (args.source === "manual") throw new Error("模拟拒绝");
          connected = true;
        }
        if (operation === "cdp_disconnect") connected = false;
        return { connected };
      },
    };
  });
  await page.goto(server.resolvedUrls.local[0] + name + ".html");
  const selector = page.getByLabel("调试浏览器");
  const click = name => page.getByRole("button", { name, exact: true }).click();
  const calls = () => page.evaluate(() => window.calls);
  await selector.selectOption("chromium");
  assert.deepEqual(await calls(), [{ operation: "cdp_status", args: {} }]);
  await click("连接 CDP");
  await page.getByText("已直连", { exact: false }).waitFor();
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
  assert.deepEqual((await calls()).slice(1), [
    { operation: "cdp_connect", args: { source: "chromium", endpoint: undefined } },
    { operation: "cdp_disconnect", args: {} },
    { operation: "cdp_status", args: {} },
    { operation: "cdp_connect", args: { source: "manual", endpoint: address } },
  ]);
  assert.deepEqual(errors, []);
  console.log("Chrome CDP settings passed with mocked IPC");
} finally {
  await browser?.close();
  await server?.close();
  await Promise.all(["html", "tsx"].map(ext => unlink(`${name}.${ext}`).catch(() => {})));
}
