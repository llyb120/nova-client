import assert from "node:assert/strict";

// Sample the real canvas, including camera, speed lines and debris. Use the
// animation clock so a slow CI runner cannot accidentally skip a short hold.
export async function checkJeanneBattle(page, atlas) {
  // The Starlink production build adds a content hash to the atlas name.
  const canvas = page.locator(`.jeanne-battle:has(img[src*="/${atlas}"]) .jeanne-page`);
  await canvas.waitFor();
  const { call, recoil, hits } = await canvas.evaluate(async el => {
    const [clock] = el.parentElement.getAnimations();
    const sample = document.createElement("canvas");
    sample.width = 32;
    sample.height = 20;
    const ctx = sample.getContext("2d", { willReadFrequently: true });
    const frame = async t => {
      clock.currentTime = t;
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      ctx.drawImage(el, 0, 0, 32, 20);
      const data = ctx.getImageData(0, 0, 32, 20).data;
      let color = 0;
      for (let i = 0; i < data.length; i += 4) {
        const [r, g, b] = data.subarray(i, i + 3);
        if (Math.max(r,g,b) - Math.min(r,g,b) > 26) color++;
      }
      return { color, pixels: sample.toDataURL() };
    };
    clock.pause();
    const call = await frame(2200);
    const recoil = await frame(5320);
    const hits = [];
    for (const [start, end] of [[3140, 3240], [4230, 4390], [6440, 6640]]) {
      const before = await frame(start - 100);
      const hit = await frame(start);
      const hold = await frame(end);
      const after = await frame(end + 140);
      hits.push(before.pixels !== hit.pixels && hit.pixels === hold.pixels &&
        hold.pixels !== after.pixels && hit.color > 100);
    }
    clock.play();
    return { call, recoil, hits };
  });
  assert.ok(call.color > 100 && recoil.color > 100 && call.pixels !== recoil.pixels);
  assert.deepEqual(hits, [true, true, true], "Flag, clash and breakthrough each land, hold and release in colour");
}

export async function testJeanneAtlas(browser, url) {
  for (const width of [390, 360, 1280]) {
    const page = await browser.newPage({ viewport: { width, height: 844 }, isMobile: width < 500, hasTouch: width < 500, serviceWorkers: "block" });
    const errors = [];
    page.on("pageerror", e => errors.push(e.message));
    try {
      await page.addInitScript(() => {
        let client;
        window.WebSocket = class extends WebSocket {
          constructor(...args) {
            super(...args);
            if (new URL(this.url).pathname === "/v2/starlink/client") client = this;
          }
        };
        window.disconnectJeanneTest = () => client.close(4001, "simulated radio change");
      });
      // Real production atlas bytes delivered by the Starlink relay, delayed in transit.
      const patt = /\/(avenger|ruler)-[^/]*\.webp(?:\?|$)/;
      const slow = async route => {
        await new Promise(resolve => setTimeout(resolve, 2100));
        await route.continue().catch(() => {});
      };
      await page.route(patt, slow);
      await page.goto(url, { waitUntil: "commit" });
      const select = page.locator(".jeanne-switch button"), stage = page.locator(".jeanne-battle"), canvas = page.locator(".jeanne-page");
      await select.first().waitFor();
      for (const [i, name] of [[1, "avenger"], [0, "ruler"]]) {
        const fetching = page.waitForRequest(patt);
        await select.nth(i).click();
        await fetching;
        assert.ok(await stage.isHidden(), "do not cover the workspace while loading");
        // A cold, successfully fetched sheet must not be discarded after 1.5 seconds.
        await canvas.waitFor({timeout: 8000});
        await checkJeanneBattle(page, name);
        await stage.click();
        await stage.waitFor({state:"hidden"});
        console.log("PASS", width, name, "slow Starlink atlas, changing frames and three hit-stops");
      }
      if (width === 390) {
        const input = page.locator(".home-composer textarea.composer-input");
        await input.fill("preserved draft");
        // Close the actual client socket. Keep the same host, document and draft.
        const again = page.waitForEvent("websocket", ws => new URL(ws.url()).pathname === "/v2/starlink/client");
        await page.evaluate(() => window.disconnectJeanneTest());
        const ws = await again;
        await ws.waitForEvent("framereceived");
        await select.last().click();
        await checkJeanneBattle(page,"avenger");
        await stage.click();
        assert.equal(await input.inputValue(),"preserved draft");
        console.log("PASS same-host WS reconnect, next duel and preserved draft");
      }
      assert.deepEqual(errors, []);
    } finally { await page.close(); }
  }

  // Each interference scenario needs a cold image. A decoded sheet in the
  // previous document can be reused without a request, even without HTTP caching.
  for (const action of ["typing", "scroll", "off", "reduce", "switch"]) {
    const page = await browser.newPage({ viewport:{width:390,height:844}, hasTouch:true, isMobile:true, serviceWorkers:"block" });
    try {
      let release;
      const hold = new Promise(resolve => { release = resolve; });
      const req = /\/avenger-[^/]*\.webp/;
      await page.route(req, async route => { await hold; await route.continue().catch(() => {}); });
      await page.goto(url,{waitUntil:"commit"});
      const buttons = page.locator(".jeanne-switch button"), stage = page.locator(".jeanne-battle");
      await buttons.first().waitFor();
      if (await buttons.first().getAttribute("aria-pressed") !== "true") {
        await buttons.first().click();
        await stage.click();
      }
      const pending = page.waitForRequest(req);
      await buttons.last().click();
      await pending;
      const draft = page.locator(".home-composer textarea.composer-input");
      assert.ok(await stage.isHidden());
      if (action === "typing") await draft.fill("preserved");
      if (action === "scroll") await draft.dispatchEvent("wheel", {deltaY:100});
      if (action === "off") await page.locator(".fate-home .fate-motion").click();
      if (action === "reduce") await page.emulateMedia({reducedMotion:"reduce"});
      if (action === "switch") await buttons.first().click();
      release();
      if (action === "switch") {
        await checkJeanneBattle(page,"ruler");
        await stage.click();
      }
      await page.waitForFunction(() => !document.querySelector(".jeanne-battle img")?.hasAttribute("src"));
      assert.ok(await stage.isHidden(), "stale duel after " + action);
      if (action === "typing") assert.equal(await draft.inputValue(),"preserved");
      console.log("PASS no late overlay after",action);
    } finally { await page.close(); }
  }
}
