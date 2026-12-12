// node scripts/conan-backdrop.test.mjs
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { build } from "esbuild";
import { chromium } from "playwright-core";

const bundle = await build({
  entryPoints: ["src/zhaolieBackdrop.ts"],
  bundle: true,
  write: false,
  globalName: "backdrop",
  loader: { ".webp": "dataurl" },
});
const executablePath = process.env.TEST_BROWSER || chromium.executablePath();
const browser = await chromium.launch(existsSync(executablePath) ? { executablePath } : { channel: "chrome" });
try {
  const page = await browser.newPage({ viewport: { width: 1344, height: 756 } });
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.setContent('<main><canvas id="art"></canvas><canvas id="fx"></canvas></main>');
  await page.addScriptTag({ content: bundle.outputFiles[0].text });
  await page.evaluate(() => {
    // 手动推进 60 Hz 时间轴，独立统计人物和氛围层的绘制次数。
    let frame;
    let now = 1000;
    window.requestAnimationFrame = (callback) => { frame = callback; return 1; };
    window.cancelAnimationFrame = () => { frame = undefined; };
    const art = document.getElementById("art");
    const fx = document.getElementById("fx");
    const gl = art.getContext("webgl");
    const ctx = fx.getContext("2d");
    const clear = gl.clear.bind(gl);
    const clearRect = ctx.clearRect.bind(ctx);
    let counts;
    gl.clear = (...args) => { counts.art++; clear(...args); };
    ctx.clearRect = (...args) => { counts.fx++; clearRect(...args); };
    const reset = () => { counts = { art: 0, fx: 0 }; };
    reset();
    window.advance = (steps) => {
      reset();
      for (let i = 0; i < steps; i++) {
        const callback = frame;
        frame = undefined;
        callback?.(now += 1000 / 60);
      }
      return counts;
    };
    window.pixels = ([x, y, w, h]) => {
      const data = new Uint8Array(w * h * 4);
      gl.readPixels(x, art.height - y - h, w, h, gl.RGBA, gl.UNSIGNED_BYTE, data);
      return data;
    };
    window.dispose = backdrop.mountZhaolieBackdrop(fx, art);
  });
  for (const [theme, pin, hair, cloth] of [
    ["kid-dark", [944, 101, 45, 25], [1000, 140, 25, 39], [1180, 65, 130, 180]],
    ["haibara-light", [883, 118, 42, 16], [797, 166, 60, 78], [720, 575, 115, 105]],
  ]) {
    await page.evaluate((theme) => { document.documentElement.dataset.theme = theme; }, theme);
    await page.waitForFunction((theme) => {
      advance(1);
      return document.querySelector("main").dataset.conanGl === theme;
    }, theme, { polling: 20, timeout: 5000 });
    const result = await page.evaluate((regions) => {
      advance(1);
      const before = regions.map(pixels);
      const counts = advance(60);
      const changed = regions.map((r, i) => {
        const after = pixels(r);
        return after.some((v, j) => Math.abs(v - before[i][j]) > 3);
      });
      const host = document.querySelector("main");
      host.classList.add("app-in-session");
      const chat = advance(60);
      host.classList.remove("app-in-session");
      return { changed, counts, chat };
    }, [pin, hair, cloth]);
    assert.deepEqual(result.changed, [false, true, true], theme + " anchored roots and moving tips");
    assert.deepEqual(result.counts, { art: 60, fx: 30 });
    assert.deepEqual(result.chat, { art: 30, fx: 30 });
    await page.emulateMedia({ reducedMotion: "reduce" });
    await page.waitForFunction(() => advance(2).art === 0, null, { polling: 20 });
    assert.deepEqual(await page.evaluate(() => advance(60)), { art: 0, fx: 0 });
    await page.emulateMedia({ reducedMotion: "no-preference" });
    await page.waitForFunction(() => advance(2).art > 0, null, { polling: 20 });
    console.log("PASS", theme);
  }
  await page.evaluate(() => { document.documentElement.dataset.theme = "ink-light"; });
  assert.equal(await page.evaluate(() => document.getElementById("art").width), 1);
  await page.evaluate(() => dispose());
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
