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
