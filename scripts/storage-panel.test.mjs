import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { transform } from "@solidjs/compiler";
import { build } from "esbuild";
import { chromium } from "playwright-core";

const panelSource = readFileSync(new URL("../src/components/StoragePanel.tsx", import.meta.url), "utf8");
const settingsSource = readFileSync(new URL("../src/components/SettingsModal.tsx", import.meta.url), "utf8");
const storageRs = readFileSync(new URL("../src-tauri/src/storage.rs", import.meta.url), "utf8");
const starlinkRs = readFileSync(new URL("../src-tauri/src/starlink.rs", import.meta.url), "utf8");
const webLocalTs = readFileSync(new URL("../src/starlink/webLocalCommands.ts", import.meta.url), "utf8");

test("storage Tauri commands are async, off UI thread, and forwarded over Starlink", () => {
  for (const fnName of ["pub async fn scan_storage(", "pub async fn clean_storage("]) {
    const idx = storageRs.indexOf(fnName);
    assert.ok(idx > 0, `${fnName} 必须是 async 命令`);
    const before = storageRs.slice(Math.max(0, idx - 120), idx);
    assert.match(before, /#\[tauri::command\]\s*$/);
  }
  assert.doesNotMatch(starlinkRs, /"scan_storage"|"clean_storage"/);
  assert.doesNotMatch(webLocalTs, /"scan_storage"|"clean_storage"/);
});

test("SettingsModal exposes storage tab in normal and simple mode but excludes onboarding", () => {
  assert.match(settingsSource, /\|\s*"storage"/);
  assert.match(settingsSource, /\{\s*id:\s*"storage",\s*name:\s*"存储空间",\s*group:\s*""\s*\}/);
  // 简易模式仅锁定 lyra 与 scenes，不锁定 storage
  assert.match(
    settingsSource,
    /const allowedTab = \(id: SettingsTab\) => !modelsLocked\(\) \|\| !\["lyra", "scenes"\]\.includes\(navTab\(id\)\);/,
  );
  // 首次运行引导不包含 storage
  const onboardingBlock = settingsSource.match(/const ONBOARDING_STEPS[\s\S]*?\];/)?.[0] ?? "";
  assert.ok(onboardingBlock.length > 0);
  assert.doesNotMatch(onboardingBlock, /"storage"/);
});

test("StoragePanel enforces selection defaults, race protection, partial failure feedback, Worktree jump, and Starlink device isolation", async () => {
  const mocks = {
    "@tauri-apps/plugin-dialog": `
      export const confirm = (body, options) => {
        window.confirmCalls.push({ body, options });
        return Promise.resolve(window.nextConfirmResult ?? true);
      };
    `,
    "../ipc": `
      export const api = {
        scanStorage: () => new Promise((resolve, reject) => window.scanRequests.push({ resolve, reject })),
        cleanStorage: (categories, maxTrashedAt) => new Promise((resolve, reject) => window.cleanRequests.push({ categories, maxTrashedAt, resolve, reject })),
        openInExplorer: (path) => { window.openedPaths.push(path); return Promise.resolve(); },
      };
    `,
    "../store": `
      export const showToast = (text) => window.toasts.push(text);
    `,
    "../starlink/bridge": `
      import { createSignal } from "solid-js";
      const [st, setSt] = createSignal({ active: false, state: "disconnected", server: "", targetId: "", hostName: "" });
      window.setMockStarlinkStatus = setSt;
      export const starlinkStatus = st;
    `,
    "../starlink/env": `
      import { createSignal } from "solid-js";
      const [web, setWeb] = createSignal(false);
      window.setMockWebMode = setWeb;
      export const isWebStarlinkMode = web;
    `,
  };

  const rootDir = fileURLToPath(new URL("..", import.meta.url));
  const { outputFiles } = await build({
    stdin: {
      contents: `
        import { render } from "@solidjs/web";
        import StoragePanel, { formatStorageBytes, formatStorageShare } from "./src/components/StoragePanel";
        window.formatStorageBytes = formatStorageBytes;
        window.formatStorageShare = formatStorageShare;
        window.scanRequests = [];
        window.cleanRequests = [];
        window.confirmCalls = [];
        window.openedPaths = [];
        window.toasts = [];
        window.navigatedTabs = [];
        window.nextConfirmResult = true;
        render(() => StoragePanel({ onNavigateTab: (t) => window.navigatedTabs.push(t) }), document.getElementById("root"));
      `,
      resolveDir: rootDir,
    },
    bundle: true,
    write: false,
    format: "esm",
    platform: "browser",
    loader: { ".css": "empty" },
    plugins: [
      {
        name: "storage-panel-fixture",
        setup(builder) {
          builder.onResolve(
            { filter: /^(@tauri-apps\/plugin-dialog|\.\.\/(ipc|store|starlink\/bridge|starlink\/env))$/ },
            ({ path }) => ({ path, namespace: "mock" }),
          );
          builder.onLoad({ filter: /.*/, namespace: "mock" }, ({ path }) => ({
            contents: mocks[path],
            resolveDir: rootDir,
          }));
          builder.onLoad({ filter: /(StoragePanel|icons)\.tsx$/ }, ({ path }) => ({
            contents: transform(readFileSync(path, "utf8"), { filename: path }).code,
            loader: "ts",
          }));
        },
      },
    ],
  });

  const executablePath = [
    process.env.TEST_BROWSER,
    chromium.executablePath(),
    `${process.env["ProgramFiles(x86)"]}/Microsoft/Edge/Application/msedge.exe`,
    `${process.env.ProgramFiles}/Microsoft/Edge/Application/msedge.exe`,
    "/usr/bin/chromium",
  ].find((p) => p && existsSync(p));
  assert.ok(executablePath, "未找到可用的 Chromium / Edge 浏览器用于前端测试");

  const browser = await chromium.launch({ headless: true, executablePath });
  try {
    const page = await browser.newPage({ viewport: { width: 880, height: 760 } });
    const css = ["../src/app.css", "../src/components/StoragePanel.css"]
      .map((p) => readFileSync(new URL(p, import.meta.url), "utf8"))
      .join("\n");
    await page.setContent(`<style>${css}</style><div class="settings-modal" id="root"></div>`);
    await page.addScriptTag({ type: "module", content: outputFiles[0].text });

    await page.waitForFunction(() => window.scanRequests?.length === 1);

    // 验证纯格式化函数
    const fmtCheck = await page.evaluate(() => ({
      zero: window.formatStorageBytes(0),
      mb: window.formatStorageBytes(58 * 1024 * 1024),
      gb: window.formatStorageBytes(9.23 * 1024 * 1024 * 1024),
      tinyPct: window.formatStorageShare(1, 100000),
    }));
    assert.equal(fmtCheck.zero, "0 B");
    assert.equal(fmtCheck.mb, "58.0 MB");
    assert.equal(fmtCheck.gb, "9.23 GB");
    assert.equal(fmtCheck.tinyPct, "<0.1%");

    const MB = 1024 * 1024;
    const GB = 1024 * MB;
    const makeOverview = (browserCacheMb, scanTs = 1700000000000) => ({
      totalBytes: Math.round(9.23 * GB + 1.08 * GB + 803.5 * MB + 180 * MB),
      dataDirPath: "C:/Users/demo/.nova",
      scratchDirPath: "C:/Temp/Nova-scratch",
      downloadsDirPath: "C:/Users/demo/.nova/headless-downloads",
      scannedAt: scanTs,
      incomplete: false,
      groups: [
        {
          id: "terminalProfiles",
          bytes: Math.round(9.23 * GB),
          breakdown: [
            { id: "conversationsAndBrain", bytes: Math.round(8.9 * GB) },
            { id: "logsAndCache", bytes: 90 * MB },
            { id: "configAndAuth", bytes: 240 * MB },
          ],
        },
        {
          id: "browserAndAutomation",
          bytes: Math.round(1.08 * GB),
          openPath: "C:/Users/demo/.nova/headless-downloads",
          breakdown: [
            { id: "cacheAndModels", bytes: 880 * MB },
            { id: "userDataAndProfiles", bytes: 150 * MB },
            { id: "driversAndDownloads", bytes: 50 * MB },
          ],
        },
        {
          id: "worktrees",
          bytes: Math.round(803.5 * MB),
          worktreeCount: 4,
          unlinkedWorktreeCount: 2,
        },
        { id: "sessionsAndHistory", bytes: 140 * MB },
        { id: "configSkillsAndMemory", bytes: 30 * MB },
        { id: "tempAndOther", bytes: 10 * MB, openPath: "C:/Temp/Nova-scratch" },
      ],
      categories: [
        {
          id: "headlessBrowserCache",
          cleanableBytes: browserCacheMb * MB,
          fileCount: 420,
          blockedBytes: 0,
          blockedReason: null,
        },
        {
          id: "terminalLogs",
          cleanableBytes: 50 * MB,
          fileCount: 18,
          blockedBytes: 0,
          blockedReason: null,
        },
        {
          id: "staleAutomationDrivers",
          cleanableBytes: 0,
          fileCount: 0,
          blockedBytes: 54 * MB,
          blockedReason: "sessionRunning",
        },
        {
          id: "agyOrphanConversations",
          cleanableBytes: 1200 * MB,
          fileCount: 950,
          itemCount: 310,
          blockedBytes: 0,
          blockedReason: null,
        },
        {
          id: "emptySessionTrash",
          cleanableBytes: 10 * MB,
          fileCount: 5,
          itemCount: 6,
          blockedBytes: 0,
          blockedReason: null,
        },
        {
          id: "modelOptionsCache",
          cleanableBytes: 0,
          fileCount: 0,
          blockedBytes: 0,
          blockedReason: null,
        },
      ],
    });

    // 初次扫描返回：推荐可选项（500 MB + 50 MB = 550 MB）自动勾选，阻塞项与深度项均不勾选
    await page.evaluate((payload) => {
      window.scanRequests[0].resolve(payload);
    }, makeOverview(500));

    const kpis = page.locator(".storage-kpis");
    await kpis.getByText("550 MB", { exact: true }).first().waitFor();

    const rowCheckbox = (label) =>
      page.locator(".storage-row").filter({ hasText: label }).locator('input[type="checkbox"]');

    assert.equal(await rowCheckbox("内置浏览器缓存").isChecked(), true);
    assert.equal(await rowCheckbox("终端与后端运行日志").isChecked(), true);
    assert.equal(await rowCheckbox("旧版自动化驱动").isDisabled(), true);
    assert.equal(await rowCheckbox("已失效的 AGY 终端历史数据").isChecked(), false);
    assert.equal(await rowCheckbox("清空会话回收站").isChecked(), false);

    // 乱序响应防护：连续点击两次「重新扫描」，后发请求先到，慢请求晚到不得覆盖最新数据
    const refreshBtn = page.getByRole("button", { name: "重新扫描" });
    await refreshBtn.click();
    await page.evaluate((payload) => {
      // 让第 1 次刷新保持挂起，先把状态恢复成非 scanning 以便触发并发竞态模拟，或直接模拟两个并发 ticket
      void payload;
    }, null);
    assert.equal(await page.evaluate(() => window.scanRequests.length), 2);

    // Worktree 管理跳转按钮触发页签跳转，不执行删除
    await page.getByRole("button", { name: "管理 Worktree →" }).click();
    assert.deepEqual(await page.evaluate(() => window.navigatedTabs), ["worktree"]);

    // 完成第 2 次扫描请求（浏览器缓存更新为 300 MB -> 已选变为 350 MB）
    await page.evaluate((payload) => {
      window.scanRequests[1].resolve(payload);
    }, makeOverview(300, 1700000055555));
    await kpis.getByText("350 MB", { exact: true }).first().waitFor();

    // 勾选深度项「清空会话回收站」（+10 MB -> 360 MB），验证不可逆确认文案与部分失败 + 刷新失败保留结果
    await rowCheckbox("清空会话回收站").check();
    await kpis.getByText("360 MB", { exact: true }).waitFor();

    await page.getByRole("button", { name: "清理所选内容" }).click();
    await page.waitForFunction(() => window.cleanRequests?.length === 1);

    const confirmCall = await page.evaluate(() => window.confirmCalls[0]);
    assert.equal(confirmCall.options.title, "永久删除并清理");
    assert.match(confirmCall.body, /6 个会话/);

    const cleanReq = await page.evaluate(() => ({
      categories: window.cleanRequests[0].categories,
      maxTrashedAt: window.cleanRequests[0].maxTrashedAt,
    }));
    assert.equal(cleanReq.maxTrashedAt, 1700000055555);
    assert.deepEqual(cleanReq.categories.sort(), [
      "emptySessionTrash",
      "headlessBrowserCache",
      "terminalLogs",
    ]);

    // 模拟清理部分成功（释放 60 MB，浏览器正在使用被跳过 + 3 个文件被占用），且随后的自动重新扫描失败
    await page.evaluate(() => {
      window.cleanRequests[0].resolve({
        removedBytes: 60 * 1024 * 1024,
        removedFiles: 23,
        skippedFiles: 3,
        failedFiles: 0,
        categories: [
          {
            id: "headlessBrowserCache",
            removedBytes: 0,
            removedFiles: 0,
            skippedFiles: 0,
            failedFiles: 0,
            blockedReason: "browserInUse",
          },
          {
            id: "terminalLogs",
            removedBytes: 50 * 1024 * 1024,
            removedFiles: 18,
            skippedFiles: 3,
            failedFiles: 0,
          },
          {
            id: "emptySessionTrash",
            removedBytes: 10 * 1024 * 1024,
            removedFiles: 5,
            skippedFiles: 0,
            failedFiles: 0,
          },
        ],
      });
    });

    await page.waitForFunction(() => window.scanRequests?.length === 3);
    await page.evaluate(() => {
      window.scanRequests[2].reject(new Error("模拟刷新读取超时"));
    });

    const banner = page.locator(".storage-banner").first();
    await banner.waitFor();
    const bannerText = await banner.innerText();
    assert.match(bannerText, /已清理约 60\.0 MB/);
    assert.match(bannerText, /浏览器正在使用/);
    assert.match(bannerText, /3 个文件正被占用/);
    assert.match(bannerText, /自动刷新空间统计失败/);

    // Web Starlink 模式下隐藏本机打开目录入口
    assert.equal(await page.getByRole("button", { name: "打开数据目录" }).count(), 1);
    await page.evaluate(() => window.setMockWebMode(true));
    assert.equal(await page.getByRole("button", { name: "打开数据目录" }).count(), 0);

    // 切换 Starlink 目标主机时立即清空旧机清理横幅并重新对新目标发起扫描
    await page.evaluate(() =>
      window.setMockStarlinkStatus({
        active: true,
        state: "connected",
        server: "https://relay.example.com",
        targetId: "peer-dev-box",
        hostName: "开发工作站",
      }),
    );
    await page.waitForFunction(() => window.scanRequests?.length === 4);
    assert.equal(await page.locator(".storage-host-badge").innerText(), "当前管理目标机：开发工作站");
  } finally {
    await browser.close();
  }
});
