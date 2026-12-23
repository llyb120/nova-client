import assert from "node:assert/strict";
import { rm, writeFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";
import { createServer } from "vite";
import { chromium } from "playwright-core";

// 1. Unit tests for KiritsuguPrefs normalization & localStorage resilience
{
  const { outputFiles } = await build({
    entryPoints: [fileURLToPath(new URL("../src/components/fate/kiritsugu/prefs.ts", import.meta.url))],
    bundle: true,
    platform: "node",
    format: "esm",
    write: false,
  });
  const modUrl = `data:text/javascript;base64,${Buffer.from(outputFiles[0].contents).toString("base64")}`;
  const prevStorage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  try {
    const store = new Map();
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      value: {
        getItem: (k) => store.get(k) ?? null,
        setItem: (k, v) => store.set(k, String(v)),
        removeItem: (k) => store.delete(k),
      },
    });
    const { KIRITSUGU_STORAGE_KEY, normalizeKiritsuguPrefs, readKiritsuguPrefs, writeKiritsuguPrefs } =
      await import(modUrl);

    assert.equal(readKiritsuguPrefs(), null, "Empty storage must return null without writing defaults");
    assert.equal(store.has(KIRITSUGU_STORAGE_KEY), false);

    store.set(KIRITSUGU_STORAGE_KEY, "{broken json");
    assert.equal(readKiritsuguPrefs(), null, "Corrupt JSON must fall back to null");

    store.set(KIRITSUGU_STORAGE_KEY, JSON.stringify([1, 2, 3]));
    assert.equal(readKiritsuguPrefs(), null, "Array payload must fall back to null");

    // Static manga mode forces play=false and preserves valid frame/letters/rate
    writeKiritsuguPrefs({
      book: true,
      play: true,
      time: 15.2,
      frame: 2,
      letters: false,
      rate: 1.5,
      saved: 7.9,
      resumeMain: false,
      savedFrame: 1,
    });
    assert.deepEqual(readKiritsuguPrefs(), {
      book: true,
      play: false,
      time: 15.2,
      frame: 2,
      letters: false,
      rate: 1.5,
      saved: 7.9,
      resumeMain: false,
      savedFrame: 1,
    });

    // EX chapter (page 6, >= 54.6s) only has 3 frames (0..2); frame=3 clamps to -1
    assert.equal(normalizeKiritsuguPrefs({ book: true, time: 56, frame: 3 }).frame, -1);
    assert.equal(normalizeKiritsuguPrefs({ book: true, time: 56, frame: 2 }).frame, 2);

    // Finished timestamps (main reel 54.6 - 0.001, bonus reel 67 - 0.001) force play=false; 54.6s is bonus start
    const endedMain = normalizeKiritsuguPrefs({ book: false, play: true, time: 54.6 - 0.001 });
    assert.equal(endedMain.play, false);
    assert.equal(endedMain.time, 54.6 - 0.001);
    const bonusStart = normalizeKiritsuguPrefs({ book: false, play: true, time: 54.6 });
    assert.equal(bonusStart.play, true);
    const endedBonus = normalizeKiritsuguPrefs({ book: false, play: true, time: 67 });
    assert.equal(endedBonus.play, false);
    assert.equal(endedBonus.time, 67 - 0.001);

    // Invalid rate/time/frame sanitize safely
    const sanitized = normalizeKiritsuguPrefs({
      book: false,
      play: false,
      time: -10,
      frame: 2,
      letters: "bad",
      rate: 99,
      saved: 999,
      savedFrame: 9,
    });
    assert.deepEqual(sanitized, {
      book: false,
      play: false,
      time: 0,
      frame: -1,
      letters: true,
      rate: 1,
      saved: 54.6 - 0.001,
      resumeMain: false,
      savedFrame: -1,
    });

    // Storage quota exceptions must never throw
    Object.defineProperty(globalThis, "localStorage", {
      configurable: true,
      value: {
        getItem: () => {
          throw new Error("denied");
        },
        setItem: () => {
          throw new Error("quota");
        },
      },
    });
    assert.equal(readKiritsuguPrefs(), null);
    assert.doesNotThrow(() => writeKiritsuguPrefs(sanitized));
  } finally {
    if (prevStorage) Object.defineProperty(globalThis, "localStorage", prevStorage);
    else delete globalThis.localStorage;
  }
}

// 2. End-to-end UI verification in real Chromium via Vite
const name = `kiritsugu-prefs-${process.pid}`;
let server, browser;
try {
  await writeFile(
    `${name}.html`,
    `<!doctype html><html lang="zh-CN"><meta charset="utf-8"><link rel="icon" href="data:,"><body><div id="root"></div><script type="module" src="/${name}.tsx"></script></body></html>`,
  );
  await writeFile(
    `${name}.tsx`,
    `
    import { Show, flush } from 'solid-js';
    import { render } from '@solidjs/web';
    import { ChatView } from './src/components/ChatView';
    import { HomeView } from './src/components/HomeView';
    import { SessionTabs } from './src/components/SessionTabs';
    import { TitleBar } from './src/components/TitleBar';
    import { Sidebar } from './src/components/Sidebar';
    import { SkyBackdrop } from './src/components/SkyBackdrop';
    import { initTheme, setState, setTheme, state } from './src/store';
    import '@fontsource-variable/inter';
    import '@fontsource-variable/jetbrains-mono';
    import './src/app.css';
    localStorage.setItem('fd:theme', 'fate-kiritsugu');
    initTheme();
    const home = () => !state.currentId;
    flush(() => setState(s => {
      s.theme = 'fate-kiritsugu';
      s.settings = { lyraEnabled: true, relayToken: '', sceneModels: {}, terminalMenus: [], autoMode: false };
      s.threads = [{ id: 'id0', title: '测试会话', agentKind: 'lyra', cwd: 'D:/code/nova', createdAt: 1, updatedAt: 1 }];
    }));
    const setHome = (enabled: boolean) => flush(() => {
      setState(s => {
        s.currentId = enabled ? null : 'id0';
        s.title = '测试会话';
        s.agentKind = 'lyra';
        s.cwd = 'D:/code/nova';
        s.items = enabled ? [] : [
          { id: 1, type: 'user', text: '测试', ts: 1 },
          { id: 2, type: 'assistant', text: '收到', ts: 2 },
          { id: 3, type: 'turn', ts: 2, durationMs: 500, stopReason: 'end_turn' },
        ];
      });
    });
    (window as any).test = { setHome, setTheme };
    render(() => (
      <div class={{ app: true, "app-in-session": !home() }}>
        <SkyBackdrop atlas={home()} />
        <TitleBar tabs={<SessionTabs />} />
        <div class="app-body">
          <Sidebar onOpenSettings={() => {}} onOpenInbox={() => {}} onOpenUpdate={() => {}} />
          <Show when={home()} fallback={<ChatView />}><HomeView /></Show>
        </div>
      </div>
    ), document.getElementById('root')!);
  `,
  );

  server = await createServer({
    optimizeDeps: { entries: [`${name}.html`] },
    server: { host: "127.0.0.1", port: 22400 + (process.pid % 500), strictPort: false },
  });
  await server.listen();
  const port = server.config.server.port;
  browser = await chromium.launch({
    ...(process.env.TEST_BROWSER ? { executablePath: process.env.TEST_BROWSER } : { channel: "msedge" }),
    headless: true,
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.addInitScript(() => {
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
      transformCallback: () => 0,
      unregisterCallback: () => {},
      invoke: async (cmd) => {
        if (cmd === "scratch_dir") return "D:/code/nova";
        if (cmd === "plugin:app|version") return "0.1.820";
        if (cmd.startsWith("list_")) return [];
        if (cmd === "get_status") return { connected: true, agent: { name: "lyra", version: "1" } };
        if (cmd === "get_relay_status") return { connected: false, peers: [] };
        if (cmd === "get_model_options") return { configOptions: [] };
        if (cmd === "is_git_repo") return false;
        if (cmd === "orchestrator_snapshot") return { sessions: {}, activeRuns: [] };
        return null;
      },
    };
  });

  await page.goto(`http://127.0.0.1:${port}/${name}.html`, { waitUntil: "domcontentloaded" });
  await page.locator(".kiri-ready").waitFor();

  // First visit with empty storage: dynamic storyboard starts playing automatically.
  await page.waitForFunction(() => (document.querySelector(".kiri-seek")?.valueAsNumber ?? 0) > 0);
  const readerBtn = page.locator(".kiri-reader");
  assert.match((await readerBtn.textContent()) ?? "", /阅读漫画/);

  // Switch to static manga mode ("阅读漫画"), select chapter 03, zoom panel 1, and hide text.
  await readerBtn.click();
  await page.locator(".kiri.kiri-book").waitFor();
  assert.match((await readerBtn.textContent()) ?? "", /播放分镜/);
  await page.locator('.kiri-acts button[title="骑士的末路"]').click();
  await page.locator('.kiri-acts button[title="骑士的末路"][aria-pressed="true"]').waitFor();
  const frames = page.locator(".kiri-page .frame");
  await frames.nth(1).waitFor();
  await frames.nth(1).click();
  await page.locator(".kiri-page .zoomed").waitFor();
  await page.locator('.kiri-tools button[title="隐藏文字"]').click();
  await page.locator(".kiri.kiri-clean").waitFor();

  const assertMangaRestored = async (context) => {
    await page.locator(".kiri.kiri-ready.kiri-book.kiri-clean").waitFor();
    assert.equal(await page.locator(".kiri-main").isHidden(), true, `${context}: playback bar must stay hidden in manga mode`);
    assert.equal(
      await page.locator('.kiri-acts button[title="骑士的末路"]').getAttribute("aria-pressed"),
      "true",
      `${context}: chapter 03 must be preserved`,
    );
    await page.locator(".kiri-page .zoomed").waitFor();
    assert.equal(await readerBtn.isDisabled(), false, `${context}: 播放分镜 button must remain clickable`);
    assert.match((await readerBtn.textContent()) ?? "", /播放分镜/, `${context}: button must show 播放分镜`);
    const saved = await page.evaluate(() => JSON.parse(localStorage.getItem("fd:fate:kiritsugu") || "null"));
    assert.equal(saved?.book, true, `${context}: book=true persisted`);
    assert.equal(saved?.play, false, `${context}: play=false persisted`);
    assert.equal(saved?.frame, 1, `${context}: zoomed panel frame=1 persisted`);
    assert.equal(saved?.letters, false, `${context}: letters=false persisted`);
  };

  // Remount case A: enter a chat thread and return to Home (new session)
  await page.evaluate(() => window.test.setHome(false));
  await page.getByText("Master  ⁄  卫宫切嗣").waitFor();
  await page.evaluate(() => window.test.setHome(true));
  await assertMangaRestored("after returning from chat thread");

  // Remount case B: switch Fate character to Saber and back to Master
  await page.evaluate(() => window.test.setTheme("fate-saber"));
  await page.locator('.fate-home[data-scene]').waitFor();
  await page.evaluate(() => window.test.setTheme("fate-kiritsugu"));
  await assertMangaRestored("after switching character and back");

  // Remount case C: full page reload
  await page.reload({ waitUntil: "domcontentloaded" });
  await assertMangaRestored("after page reload");

  // User actively clicks "播放分镜": must switch to storyboard mode and play from chapter 03!
  await readerBtn.click();
  await page.locator(".kiri:not(.kiri-book)").waitFor();
  assert.match((await readerBtn.textContent()) ?? "", /阅读漫画/);
  await page.waitForFunction(() => (document.querySelector(".kiri-seek")?.valueAsNumber ?? 0) > 15.1);

  // In storyboard mode: change speed to 1.5x, restore text, and pause playback.
  const speedBtn = page.locator('.kiri-main button[title="调整播放速度"]');
  await speedBtn.click(); // 1.25x
  await speedBtn.click(); // 1.5x
  assert.equal((await speedBtn.textContent())?.trim(), "1.5×");
  await page.locator('.kiri-tools button[title="显示文字"]').click();
  await page.locator(".kiri:not(.kiri-clean)").waitFor();
  const playBtn = page.locator(".kiri-play");
  await playBtn.click();
  assert.equal(await playBtn.getAttribute("aria-label"), "继续播放");
  const pausedAt = await page.locator(".kiri-seek").evaluate((el) => el.valueAsNumber);

  // Reload page: must stay paused at the saved timestamp with 1.5x speed and visible text (never auto-play!).
  await page.reload({ waitUntil: "domcontentloaded" });
  await page.locator(".kiri-ready:not(.kiri-book)").waitFor();
  assert.equal(await playBtn.getAttribute("aria-label"), "继续播放");
  assert.equal((await speedBtn.textContent())?.trim(), "1.5×");
  assert.equal(await page.locator(".kiri.kiri-clean").count(), 0);
  await page.waitForTimeout(220);
  const afterWait = await page.locator(".kiri-seek").evaluate((el) => el.valueAsNumber);
  assert.ok(Math.abs(afterWait - pausedAt) < 0.05, `Paused storyboard must not advance after reload (${pausedAt} vs ${afterWait})`);

  // Bonus chapter ("月下的约定") in manga mode persists across reload and returns to previous chapter
  await readerBtn.click();
  await page.locator(".kiri.kiri-book").waitFor();
  await page.locator('.kiri-tools button[title="月下的约定"]').click();
  await page.locator(".kiri.kiri-night").waitFor();
  await page.reload({ waitUntil: "domcontentloaded" });
  await page.locator(".kiri.kiri-ready.kiri-book.kiri-night").waitFor();
  assert.match((await page.locator(".kiri-chapter").textContent()) ?? "", /EX\s*月下的约定/);
  await page.locator('.kiri-tools button[title="返回正文"]').click();
  await page.locator(".kiri.kiri-book:not(.kiri-night)").waitFor();
  assert.equal(await page.locator('.kiri-acts button[title="骑士的末路"]').getAttribute("aria-pressed"), "true");

  // Finished storyboard (seek to end -> ended) stays finished after reload without auto-replaying
  await readerBtn.click();
  await page.locator(".kiri:not(.kiri-book)").waitFor();
  await page.locator(".kiri-seek").evaluate((el) => {
    el.valueAsNumber = 54.599;
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await page.waitForFunction(() => document.querySelector(".kiri-play")?.getAttribute("aria-label") === "重新播放");
  await page.reload({ waitUntil: "domcontentloaded" });
  await page.locator(".kiri-ready:not(.kiri-book)").waitFor();
  assert.equal(await playBtn.getAttribute("aria-label"), "重新播放");
  await page.waitForTimeout(200);
  assert.equal(await playBtn.getAttribute("aria-label"), "重新播放");

  // Clicking "重新播放" restarts from 0:00 and plays
  await playBtn.click();
  await page.waitForFunction(() => {
    const v = document.querySelector(".kiri-seek")?.valueAsNumber ?? 99;
    return v > 0 && v < 5;
  });

  assert.deepEqual(errors, []);
  console.log("Kiritsugu manga & storyboard preference persistence tests passed.");
} finally {
  await browser?.close();
  await server?.close();
  await Promise.all([`${name}.html`, `${name}.tsx`].map((p) => rm(p, { force: true })));
}
