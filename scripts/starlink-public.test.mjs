import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import { pathToFileURL } from "node:url";

// File mode exercises the shipped file. In a managed Chromium that forbids
// file: URLs, first verify rejection of the real file in an opaque frame,
// then simulate the local entry predicate in memory for transport/UI tests.
export async function launchPublic(page, port, fileMode = false) {
  const file = "src/starlink/Starlink.html";
  const target = "http://relay.example:" + port;
  const wire = { errors: [], sockets: 0, binary: 0, leaks: 0 };
  page.on("pageerror", error => wire.errors.push(error.name));
  page.on("websocket", ws => {
    wire.sockets++;
    if (ws.url() !== target.replace("http:", "ws:") + "/v2/starlink/public") wire.leaks++;
    for (const event of ["framesent", "framereceived"]) ws.on(event, ({payload}) => {
      if (!Buffer.isBuffer(payload) || /sl1_[0-9a-f]{32}|web\.asset|index\.html|Only on machine B|get_settings|list_threads/.test(payload.toString("latin1"))) wire.leaks++;
      else wire.binary++;
    });
  });
  let launcher = page;
  if (fileMode) {
    await page.goto(pathToFileURL(file).href);
  } else {
    const local = http.createServer((req, res) => {
      res.setHeader("Content-Type", "text/html");
      res.end('<!doctype html><meta name="viewport" content="width=device-width"><link rel="icon" href="data:,"><iframe style="position:fixed;inset:0;border:none;width:100%;height:100%" sandbox="allow-scripts allow-downloads allow-forms"></iframe>');
    });
    await new Promise(resolve => local.listen(0, "127.0.0.1", resolve));
    try {
      await page.goto("http://127.0.0.1:" + local.address().port);
      const html = fs.readFileSync(file, "utf8");
      const load = source => page.evaluate(content => new Promise(resolve => {
        const frame = document.querySelector("iframe");
        frame.onload = () => resolve();
        frame.srcdoc = content;
      }), source);
      await load(html);
      launcher = page.frameLocator("iframe");
      assert.equal(await launcher.locator("form").isHidden(), true);
      assert.match(await launcher.locator("#status").innerText(), /单独打开本地文件/);
      assert.equal(wire.sockets, 0);
      const fixture = html.replace(/^const localEntry = .*;$/m, 'const localEntry = true;');
      assert.notEqual(html, fixture);
      await load(fixture);
    } finally {
      local.close();
    }
  }
  await launcher.locator("#server").fill(target);
  const app = launcher.frameLocator("iframe");
  const submit = async code => {
    await page.bringToFront();
    await launcher.locator("#code").fill(code);
    await launcher.locator("#connect").tap();
    await launcher.locator("#code").evaluate(input => { if (input.value) throw Error("Form did not submit"); });
  };
  const ready = async theme => {
    await app.locator(".home-composer").waitFor();
    await app.locator('html[data-theme="' + theme + '"]').waitFor({state: "attached"});
    assert.equal(await launcher.locator("#code").inputValue(), "");
    assert.ok(await app.locator("body").evaluate(() => {
      try { void parent.document; return false; } catch {}
      try { void document.cookie; return false; } catch {}
      return window.origin === "null" && !window.opener && !location.search && !location.hash;
    }));
  };
  const rejected = () => launcher.locator("#status").filter({hasText:"未通过验证"}).waitFor();
  const disconnect = async () => {
    await app.getByRole("button", {name:"打开导航",exact:true}).click();
    await app.locator('.rail-btn[aria-label="设置"]').click();
    await app.locator(".settings-tab").getByText("Starlink", {exact:true}).click();
    await app.getByRole("button", {name:"断开连接",exact:true}).click();
    await launcher.locator("#code").waitFor();
  };
  return { launcher, app, submit, ready, wire, rejected, disconnect };
}

export async function testPublic(browser, port, connectHost, codeA) {
  const context = await browser.newContext({viewport:{width:360,height:780},hasTouch:true,isMobile:true});
  context.setDefaultTimeout(14000);
  const code = () => "sl1_" + crypto.randomUUID().replaceAll("-", "");
  const codeB = code();
  let release, requested = false;
  const blocked = new Promise(resolve => { release = resolve; });
  let second = await connectHost("B", codeB, path => {
    if (path.includes("engineering-sketch-")) {
      requested = true;
      return blocked;
    }
  });
  try {
    const pages = await Promise.all([context.newPage(), context.newPage()]);
    const [a,b] = await Promise.all(pages.map(page => launchPublic(page, port, process.env.TEST_PUBLIC_FILE === "1")));
    const targetA = crypto.createHash("sha256").update(codeA).digest("hex").slice(0,16);
    const targetB = crypto.createHash("sha256").update(codeB).digest("hex").slice(0,16);
    // The authenticated first message must describe the selected pairing
    // before handing a port or any application data to the child.
    const accepted = await a.launcher.locator("body").evaluate(async (_, [code,targets]) => {
      return Promise.all(targets.map(async targetId => {
        const data = new TextEncoder().encode(JSON.stringify({op:"ready",clientId:"test",targetId}));
        try { await requireTarget(data,code); return true; } catch { return false; }
      }));
    }, [codeA,[targetA,targetB,null]]);
    assert.deepEqual(accepted,[true,false,false]);
    await a.submit("sl1_" + "0".repeat(32));
    assert.equal(a.wire.sockets,0);
    assert.equal(await a.launcher.locator("iframe").count(),0);
    console.log("PASS public launcher rejects weak format and wrong or missing target before app load");
    await a.submit(code());
    await a.rejected();
    assert.equal(await a.launcher.locator("iframe").count(),0);
    await a.submit("http://127.0.0.1/starlink/#token=" + codeA);
    await b.submit(codeB);
    await Promise.all([a.ready("ink-dark"), b.ready("ink-light")]);
    const input = b.app.locator(".home-composer textarea").first();
    await input.fill("draft while theme is waiting");
    await pages[1].waitForTimeout(750);
    assert.ok(requested, "expected artwork from B");
    assert.equal(await input.inputValue(), "draft while theme is waiting");
    release();
    await b.app.locator(".dawn-backdrop").first().evaluate(async element => {
      for (let i = 0; i < 100; i++) {
        if (getComputedStyle(element).backgroundImage.includes("blob:")) return;
        await new Promise(resolve => setTimeout(resolve,50));
      }
      throw Error("missing artwork after release");
    });
    console.log("PASS public mode composer editable while Host B artwork withheld, backdrop restored");
    const read = app => app.locator("body").evaluate(() => localStorage.getItem("test-private"));
    await a.app.locator("body").evaluate(() => localStorage.setItem("test-private","A"));
    assert.equal(await read(b.app), null);
    await b.app.getByRole("button",{name:"全部会话",exact:true}).tap();
    await b.app.getByText("Only on machine B",{exact:true}).first().waitFor();
    await a.app.getByRole("button",{name:"全部会话",exact:true}).tap();
    await a.app.locator(".session-manager-row .session-search-recent-main").first().tap();
    await a.app.locator(".chat-foot .composer").waitFor();
    const image = a.app.locator('.chat img[src^="blob:"]').first();
    assert.equal(await image.evaluate(async img => { await img.decode(); return img.naturalWidth; }), 1);
    await a.app.getByRole("button",{name:"打开工作区",exact:true}).tap();
    await a.app.getByRole("button",{name:"文件",exact:true}).tap();
    await a.app.getByRole("treeitem",{name:"README.md",exact:true}).tap();
    await a.app.getByRole("heading",{name:"Demo Project"}).waitFor();
    second.destroy();
    second = await connectHost("B", codeB);
    await b.launcher.locator("main").waitFor();
    await b.ready("ink-light");
    assert.ok(b.wire.sockets >= 2);
    await b.disconnect();
    await b.submit(codeA);
    await b.ready("ink-dark");
    assert.equal(await read(b.app), null);
    await b.disconnect();
    await b.submit(codeB);
    await b.ready("ink-light");
    const fresh = code();
    second.destroy();
    second = await connectHost("B", fresh);
    await b.rejected();
    await b.submit(codeB);
    await b.rejected();
    await b.submit(fresh);
    await b.ready("ink-light");
    assert.equal(await read(a.app),"A");
    assert.deepEqual(await context.cookies(), []);
    for (const { wire } of [a,b]) {
      assert.deepEqual(wire.errors,[]);
      assert.equal(wire.leaks,0);
      assert.ok(wire.binary > 20);
    }
    console.log("PASS public HTTP launcher, QR text/manual, encrypted frames, no cookies, two Hosts, file preview, reconnect, switch and revocation");
  } finally {
    release();
    second.destroy();
    await context.close();
  }
}
