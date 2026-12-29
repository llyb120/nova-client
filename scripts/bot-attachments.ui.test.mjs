// End-to-end Playwright verification of Nova Bot drag-and-drop & paste attachments
// (HTML5 DnD, Tauri native onDragDropEvent split-screen routing, clipboard items/files/native fallback,
// pure text paste preservation, image+text paste, validation/oversized/directory/busy feedback, click-pick/remove/send).
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chromium } from "playwright-core";
import { createServer } from "vite";
import { nativeFixture } from "./bot-entry-fixture.mjs";
import { testHostStore } from "./bot-store-fixture.mjs";

const CHROME_CANDIDATES = [
  process.env.TEST_BROWSER,
  process.env.CHROMIUM_PATH,
  "/usr/bin/chromium",
  "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
  "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
  "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
].filter(Boolean);

const executablePath = CHROME_CANDIDATES.find((p) => existsSync(p));
const PNG_1X1_BASE64 =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

const server = await createServer({
  logLevel: "error",
  server: { host: "127.0.0.1", port: 5216, strictPort: false },
});
const store = testHostStore();
let browser;

try {
  await server.listen();
  browser = await chromium.launch({ executablePath });
  const page = await browser.newPage({ viewport: { width: 1440, height: 860 } });
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.route("**/*", (r) =>
    new URL(r.request().url()).hostname === "127.0.0.1" ? r.continue() : r.abort(),
  );
  await page.exposeFunction("nativeBotStore", store.run);
  await page.addInitScript(nativeFixture);
  await page.addInitScript((pngBase64) => {
    const api = window.__TAURI_INTERNALS__;
    const baseInvoke = api.invoke;
    const baseTransform = api.transformCallback;
    const cbMap = new Map();
    const listeners = new Map();

    api.transformCallback = (fn, once) => {
      const id = baseTransform(fn, once);
      cbMap.set(id, fn);
      return id;
    };

    window.emitTauriEvent = (event, payload) => {
      const set = listeners.get(event);
      if (!set) return;
      for (const handlerId of [...set]) {
        const fn = cbMap.get(handlerId);
        if (fn) fn({ event, id: handlerId, payload });
      }
    };

    window.mockDialogPaths = null;
    window.mockClipboardPaths = [];
    window.mockClipboardImage = null;
    window.clipboardProbeCalls = [];
    window.holdCommit = null;

    api.invoke = async (cmd, args = {}) => {
      if (cmd === "plugin:event|listen") {
        if (!listeners.has(args.event)) listeners.set(args.event, new Set());
        listeners.get(args.event).add(args.handler);
        return baseInvoke(cmd, args);
      }
      if (cmd === "plugin:event|unlisten") {
        listeners.get(args.event)?.delete(args.eventId);
        return null;
      }
      if (cmd === "plugin:dialog|open") {
        return window.mockDialogPaths;
      }
      if (cmd === "read_local_attachment") {
        const path = String(args.path || "");
        if (path.endsWith("too-big.bin")) {
          throw new Error("附件过大：单个附件不能超过 20MB");
        }
        if (path.endsWith("folder")) {
          throw new Error("只能选择文件作为附件");
        }
        const name = path.split(/[\\/]/).pop() || "file.png";
        const isPng = name.endsWith(".png");
        return {
          name,
          mimeType: isPng ? "image/png" : "text/plain",
          data: isPng ? pngBase64 : btoa("local-file-content"),
          size: isPng ? 68 : 18,
        };
      }
      if (cmd === "clipboard_file_paths") {
        window.clipboardProbeCalls.push("clipboard_file_paths");
        return window.mockClipboardPaths;
      }
      if (cmd === "clipboard_image") {
        window.clipboardProbeCalls.push("clipboard_image");
        return window.mockClipboardImage;
      }
      if (cmd === "personal_bot_store" && args.op?.kind === "commit" && window.holdCommit) {
        await window.holdCommit;
      }
      if (cmd === "send_prompt") {
        window.lastSendPrompt = structuredClone(args);
      }
      return baseInvoke(cmd, args);
    };
  }, PNG_1X1_BASE64);

  await page.goto(server.resolvedUrls.local[0], { waitUntil: "domcontentloaded" });
  page.setDefaultTimeout(10000);
  await page.waitForFunction(async () => !!(await import("/src/store.ts")).state.settings);

  // Create a normal thread AND open a Bot pane in split-screen so we can verify both Bot and split-screen isolation.
  await page.evaluate(async () => {
    const api = window.__TAURI_INTERNALS__;
    const rt = await import("/src/bots/runtime.ts");
    const { refreshThreads } = await import("/src/store.ts");
    const { activateTab } = await import("/src/sessionTabsStore.ts");
    const manual = await api.invoke("create_thread", { model: "test/manual", cwd: "/synthetic" });
    await refreshThreads();
    await activateTab(manual.id, { exactThread: true });
    const id = await rt.prepareBotCreate();
    await rt.createBot("附件测试Bot", id);
    rt.select(id);
  });

  const botComposer = page.locator(".bot-panel.bot-focused .bot-composer");
  const botTextarea = botComposer.getByLabel("Bot 消息", { exact: true });
  const mainComposer = page.locator(".app-main-stage .composer");
  await botTextarea.waitFor({ state: "visible" });
  await mainComposer.waitFor({ state: "visible" });

  // 1. HTML5 dragenter / child movement / dragleave depth counting (no flicker, restores cleanly)
  const depthCheck = await page.evaluate(async () => {
    const flush = () => new Promise((resolve) => requestAnimationFrame(() => resolve()));
    const comp = document.querySelector(".bot-panel.bot-focused .bot-composer");
    const ta = comp.querySelector("textarea");
    const makeDrag = (type, withFiles, relatedTarget = null) => {
      const dt = new DataTransfer();
      if (withFiles) dt.items.add(new File(["x"], "a.txt", { type: "text/plain" }));
      else dt.setData("text/plain", "selected text");
      const ev = new DragEvent(type, { bubbles: true, cancelable: true, dataTransfer: dt, relatedTarget });
      return ev;
    };

    // Non-file text drag must NOT highlight and must NOT call preventDefault
    const textEnter = makeDrag("dragenter", false);
    comp.dispatchEvent(textEnter);
    const textOver = makeDrag("dragover", false);
    comp.dispatchEvent(textOver);
    await flush();
    const textHighlighted = comp.classList.contains("is-dragging");
    const textPrevented = textEnter.defaultPrevented || textOver.defaultPrevented;

    // File drag enter on composer -> highlight ON
    const enterComp = makeDrag("dragenter", true);
    comp.dispatchEvent(enterComp);
    await flush();
    const onAfterEnter = comp.classList.contains("is-dragging");
    const hintText = comp.querySelector(".bot-drop-hint")?.textContent?.trim() ?? "";

    // Move pointer into child textarea: enter child (depth 2) -> leave composer with relatedTarget=ta (depth 1) -> NO FLICKER!
    ta.dispatchEvent(makeDrag("dragenter", true));
    comp.dispatchEvent(makeDrag("dragleave", true, ta));
    await flush();
    const stillOnInChild = comp.classList.contains("is-dragging");

    // Leave child to outside (.bot-history) -> highlight OFF
    const outside = document.querySelector(".bot-history");
    ta.dispatchEvent(makeDrag("dragleave", true, outside));
    await flush();
    const offAfterLeave = !comp.classList.contains("is-dragging");

    return {
      textHighlighted,
      textPrevented,
      enterPrevented: enterComp.defaultPrevented,
      onAfterEnter,
      hintText,
      stillOnInChild,
      offAfterLeave,
    };
  });
  assert.equal(depthCheck.textHighlighted, false, "text drag must not highlight Bot composer");
  assert.equal(depthCheck.textPrevented, false, "text drag must not call preventDefault");
  assert.equal(depthCheck.enterPrevented, true, "file dragenter must preventDefault");
  assert.equal(depthCheck.onAfterEnter, true, "file dragenter must add is-dragging");
  assert.equal(depthCheck.hintText, "放开以添加附件", "drop hint text must appear");
  assert.equal(depthCheck.stillOnInChild, true, "moving over child elements must not flicker off");
  assert.equal(depthCheck.offAfterLeave, true, "leaving composer must restore normal state");

  // 2. HTML5 multi-file drop with 1 valid PNG + 1 valid TXT + 1 oversized (>20MB) file
  await page.evaluate((pngBase64) => {
    const comp = document.querySelector(".bot-panel.bot-focused .bot-composer");
    const bytes = Uint8Array.from(atob(pngBase64), (c) => c.charCodeAt(0));
    const png = new File([bytes], "shot.png", { type: "image/png" });
    const txt = new File(["hello"], "note.txt", { type: "text/plain" });
    const huge = new File(["x"], "huge.bin", { type: "application/octet-stream" });
    Object.defineProperty(huge, "size", { value: 21 * 1024 * 1024 });

    const dt = new DataTransfer();
    dt.items.add(png);
    dt.items.add(txt);
    dt.items.add(huge);
    comp.dispatchEvent(new DragEvent("drop", { bubbles: true, cancelable: true, dataTransfer: dt }));
  }, PNG_1X1_BASE64);

  await botComposer.locator(".image-chip[title='shot.png'] img").waitFor({ state: "visible" });
  await botComposer.locator(".image-chip[title='note.txt']").waitFor({ state: "visible" });
  assert.equal(await botComposer.locator(".image-chip[title='huge.bin']").count(), 0, "oversized file must not attach");
  await page.locator(".app-toast").getByText(/附件过大：单个文件不能超过 20MB/).waitFor({ state: "visible" });
  assert.equal(await botComposer.evaluate((el) => el.classList.contains("is-dragging")), false, "drop clears dragging state");

  // 2b. Directory-only drop must NOT add attachments and shows explicit toast
  await page.evaluate(() => {
    const comp = document.querySelector(".bot-panel.bot-focused .bot-composer");
    const fakeDrop = new Event("drop", { bubbles: true, cancelable: true });
    Object.defineProperty(fakeDrop, "dataTransfer", {
      value: {
        types: ["Files"],
        items: [{ kind: "file", webkitGetAsEntry: () => ({ isDirectory: true }), getAsFile: () => null }],
        files: [],
      },
    });
    comp.dispatchEvent(fakeDrop);
  });
  await page.locator(".app-toast").getByText(/只能选择文件作为附件/).waitFor({ state: "visible" });
  assert.equal(await botComposer.locator(".image-chip").count(), 2, "directory drop must not add any chip");

  // 3. Remove attachment regression check
  await botComposer.locator(".image-chip[title='note.txt'] .image-remove").click();
  assert.equal(await botComposer.locator(".image-chip[title='note.txt']").count(), 0);
  assert.equal(await botComposer.locator(".image-chip[title='shot.png']").count(), 1);

  // 4. Click-pick (+) button regression check
  await page.evaluate(() => {
    window.mockDialogPaths = ["C:\\tmp\\picked.txt"];
  });
  await botComposer.getByRole("button", { name: "添加附件", exact: true }).click();
  await botComposer.locator(".image-chip[title='picked.txt']").waitFor({ state: "visible" });

  // 5. Tauri native onDragDropEvent split-screen routing:
  //    a) Drop over Bot composer -> ONLY Bot highlights & receives file (inline base64 via read_local_attachment), main Composer ignores.
  const botBox = await botComposer.boundingBox();
  const mainBox = await mainComposer.boundingBox();
  const dpr = await page.evaluate(() => window.devicePixelRatio);

  await page.evaluate(
    async ({ x, y }) => {
      window.emitTauriEvent("tauri://drag-enter", { paths: ["C:\\tmp\\native-bot.png"], position: { x, y } });
      await new Promise((r) => requestAnimationFrame(r));
    },
    { x: Math.round((botBox.x + botBox.width / 2) * dpr), y: Math.round((botBox.y + botBox.height / 2) * dpr) },
  );
  assert.equal(await botComposer.evaluate((el) => el.classList.contains("is-dragging")), true, "Tauri drag over Bot highlights Bot");
  assert.equal(await mainComposer.evaluate((el) => el.classList.contains("is-dragging")), false, "Tauri drag over Bot must NOT highlight main Composer");

  await page.evaluate(
    ({ x, y }) => {
      window.emitTauriEvent("tauri://drag-drop", {
        paths: ["C:\\tmp\\native-bot.png", "C:\\tmp\\too-big.bin"],
        position: { x, y },
      });
    },
    { x: Math.round((botBox.x + botBox.width / 2) * dpr), y: Math.round((botBox.y + botBox.height / 2) * dpr) },
  );
  await botComposer.locator(".image-chip[title='native-bot.png']").waitFor({ state: "visible" });
  assert.equal(await mainComposer.locator(".image-chip").count(), 0, "main Composer must NOT receive Bot drop");
  await page.locator(".app-toast").getByText(/部分附件读取失败.*too-big\.bin/).waitFor({ state: "visible" });

  //    b) Drop over main Composer -> ONLY main Composer receives, Bot does NOT highlight or receive.
  await page.evaluate(
    async ({ x, y }) => {
      window.emitTauriEvent("tauri://drag-enter", { paths: ["C:\\tmp\\main-only.txt"], position: { x, y } });
      await new Promise((r) => requestAnimationFrame(r));
    },
    { x: Math.round((mainBox.x + mainBox.width / 2) * dpr), y: Math.round((mainBox.y + mainBox.height / 2) * dpr) },
  );
  assert.equal(await mainComposer.evaluate((el) => el.classList.contains("is-dragging")), true);
  assert.equal(await botComposer.evaluate((el) => el.classList.contains("is-dragging")), false);
  await page.evaluate(
    ({ x, y }) => {
      window.emitTauriEvent("tauri://drag-drop", { paths: ["C:\\tmp\\main-only.txt"], position: { x, y } });
    },
    { x: Math.round((mainBox.x + mainBox.width / 2) * dpr), y: Math.round((mainBox.y + mainBox.height / 2) * dpr) },
  );
  await mainComposer.locator(".image-chip[title='main-only.txt']").waitFor({ state: "visible" });
  assert.equal(await botComposer.locator(".image-chip[title='main-only.txt']").count(), 0);

  // Clear Bot attachments before paste tests
  while ((await botComposer.locator(".image-remove").count()) > 0) {
    await botComposer.locator(".image-remove").first().click();
  }

  // 6. Pure text paste preserves default behavior (no preventDefault, no native clipboard probe)
  await botTextarea.focus();
  const pureTextResult = await page.evaluate(() => {
    window.clipboardProbeCalls = [];
    const ta = document.querySelector(".bot-panel.bot-focused .bot-composer textarea");
    const dt = new DataTransfer();
    dt.setData("text/plain", "这是一段纯文本");
    const ev = new ClipboardEvent("paste", { bubbles: true, cancelable: true, clipboardData: dt });
    ta.dispatchEvent(ev);
    return { prevented: ev.defaultPrevented, probes: [...window.clipboardProbeCalls] };
  });
  assert.equal(pureTextResult.prevented, false, "pure text paste must NOT call preventDefault");
  assert.deepEqual(pureTextResult.probes, [], "pure text paste must NOT call native clipboard probes");
  assert.equal(await botComposer.locator(".image-chip").count(), 0);

  // 7. Paste screenshot (items) + paste copied image via files-only fallback + paste image+text combo
  await page.evaluate((pngBase64) => {
    const ta = document.querySelector(".bot-panel.bot-focused .bot-composer textarea");
    const bytes = Uint8Array.from(atob(pngBase64), (c) => c.charCodeAt(0));

    // 7a. Screenshot paste (clipboardData.items, unnamed image)
    const dt1 = new DataTransfer();
    dt1.items.add(new File([bytes], "", { type: "image/png" }));
    const ev1 = new ClipboardEvent("paste", { bubbles: true, cancelable: true, clipboardData: dt1 });
    ta.dispatchEvent(ev1);
    if (!ev1.defaultPrevented) throw new Error("screenshot paste must preventDefault");

    // 7b. Image + text together -> attaches image and prevents duplicate text paste
    const dt2 = new DataTransfer();
    dt2.items.add(new File([bytes], "combo.png", { type: "image/png" }));
    dt2.setData("text/plain", "combo.png");
    const ev2 = new ClipboardEvent("paste", { bubbles: true, cancelable: true, clipboardData: dt2 });
    ta.dispatchEvent(ev2);
    if (!ev2.defaultPrevented) throw new Error("image+text paste must preventDefault");

    // 7c. clipboardData.files only (items empty)
    const filesOnly = new File([bytes], "files-only.png", { type: "image/png" });
    const fakeEvent = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(fakeEvent, "clipboardData", {
      value: { items: [], files: [filesOnly], types: ["Files"], getData: () => "" },
    });
    ta.dispatchEvent(fakeEvent);
    if (!fakeEvent.defaultPrevented) throw new Error("files-only paste must preventDefault");
  }, PNG_1X1_BASE64);

  await botComposer.locator(".image-chip[title='粘贴的图片.png'] img").waitFor({ state: "visible" });
  await botComposer.locator(".image-chip[title='combo.png'] img").waitFor({ state: "visible" });
  await botComposer.locator(".image-chip[title='files-only.png'] img").waitFor({ state: "visible" });
  assert.equal(await botTextarea.inputValue(), "", "image+text paste must not inject duplicate filename into textarea");

  // 8. Windows WebView2 native clipboard fallback:
  //    8a. Copied Explorer file (empty JS clipboardData -> clipboard_file_paths -> read_local_attachment)
  await page.evaluate(() => {
    window.mockClipboardPaths = ["C:\\Users\\demo\\explorer-copy.png"];
    window.mockClipboardImage = null;
    const ta = document.querySelector(".bot-panel.bot-focused .bot-composer textarea");
    const dt = new DataTransfer();
    ta.dispatchEvent(new ClipboardEvent("paste", { bubbles: true, cancelable: true, clipboardData: dt }));
  });
  await botComposer.locator(".image-chip[title='explorer-copy.png']").waitFor({ state: "visible" });

  //    8b. Native bitmap screenshot fallback (empty JS clipboardData & empty paths -> clipboard_image)
  await page.evaluate((pngBase64) => {
    window.mockClipboardPaths = [];
    window.mockClipboardImage = {
      name: "native-snip.png",
      mimeType: "image/png",
      data: pngBase64,
      size: 68,
    };
    const ta = document.querySelector(".bot-panel.bot-focused .bot-composer textarea");
    const dt = new DataTransfer();
    ta.dispatchEvent(new ClipboardEvent("paste", { bubbles: true, cancelable: true, clipboardData: dt }));
  }, PNG_1X1_BASE64);
  await botComposer.locator(".image-chip[title='native-snip.png']").waitFor({ state: "visible" });

  // 9. Submitting / busy state: pasting or dropping while submitting shows explicit toast and does NOT corrupt in-flight attachments!
  await botTextarea.fill("请看这几张图");
  await page.evaluate(() => {
    window.holdCommit = new Promise((resolve) => {
      window.releaseCommit = resolve;
    });
  });
  await botTextarea.press("Enter");
  // Wait a tick for submitting() to become true
  await page.waitForFunction(() => {
    const btn = document.querySelector(".bot-panel.bot-focused .bot-send-btn");
    return btn && btn.disabled;
  });

  const busyPaste = await page.evaluate((pngBase64) => {
    const ta = document.querySelector(".bot-panel.bot-focused .bot-composer textarea");
    const bytes = Uint8Array.from(atob(pngBase64), (c) => c.charCodeAt(0));
    const dt = new DataTransfer();
    dt.items.add(new File([bytes], "during-send.png", { type: "image/png" }));
    const ev = new ClipboardEvent("paste", { bubbles: true, cancelable: true, clipboardData: dt });
    ta.dispatchEvent(ev);
    return ev.defaultPrevented;
  }, PNG_1X1_BASE64);
  assert.equal(busyPaste, true, "file paste while submitting must preventDefault");
  await page.locator(".app-toast").getByText(/正在发送消息，请稍后再添加附件/).waitFor({ state: "visible" });
  assert.equal(await botComposer.locator(".image-chip[title='during-send.png']").count(), 0, "must not attach while submitting");

  // Release send and verify all 5 original pasted attachments were delivered with inline base64 data & cleared cleanly
  await page.evaluate(() => {
    const rel = window.releaseCommit;
    window.holdCommit = null;
    rel();
  });
  await page.waitForFunction(() => document.querySelector(".bot-panel.bot-focused .bot-composer textarea")?.value === "");
  assert.equal(await botComposer.locator(".image-chip").count(), 0, "attachments must clear after send");
  await page.locator(".bot-panel.bot-focused .bot-user-image").first().waitFor({ state: "visible" });

  const sentImages = await page.evaluate(() => window.lastSendPrompt?.images ?? []);
  assert.equal(sentImages.length, 5, `expected 5 sent attachments, got ${sentImages.length}`);
  assert.ok(sentImages.every((img) => typeof img.data === "string" && img.data.length > 0 && !img.uri), "all Bot attachments must carry inline base64 data without uri");

  assert.deepEqual(errors, [], `unexpected page errors: ${errors.join("; ")}`);
  console.log("Bot attachment E2E checks passed (HTML5 DnD, depth anti-flicker, non-file guard, Tauri split-screen routing, items/files/native paste, pure-text paste, image+text, oversized/busy toasts, pick/remove/send).");
} finally {
  await browser?.close();
  await server.close();
  store.close();
}
