// Real Solid 2 + app.css verification for narrow rail, Chrome-style tabs, overlay panels, shortcuts, and resize guard.
import assert from 'node:assert/strict';
import { writeFile, rm } from 'node:fs/promises';
import { createServer } from 'vite';
import { chromium } from 'playwright-core';

const name = `tabs-rail-check-${process.pid}`;
let server, browser;
try {
  await writeFile(`${name}.html`, `<div id="root"></div><script type="module" src="/${name}.tsx"></script>`);
  await writeFile(`${name}.tsx`, `
    import { render } from '@solidjs/web';
    import { TitleBar } from './src/components/TitleBar';
    import { SessionTabs } from './src/components/SessionTabs';
    import { Sidebar } from './src/components/Sidebar';
    import { setState, state, openNewSession } from './src/store';
    import {
      activeTabRootId,
      closeTab,
      registerCurrentSessionActions,
      reopenLastClosedTab,
      switchTabByIndex,
      switchTabRelative,
      toggleAllSessionsModal,
    } from './src/sessionTabsStore';
    import { mountBrowserTabShortcuts } from './src/sessionShortcuts';
    import { initWindowResizeGuard } from './src/windowResize';
    import './src/app.css';

    window.__setState = setState;
    window.__state = state;
    window.__registerBridge = registerCurrentSessionActions;
    window.__newSessionCalls = 0;

    function TestApp() {
      initWindowResizeGuard();
      mountBrowserTabShortcuts({
        onNewSession: () => { window.__newSessionCalls++; openNewSession(); },
        onCloseTab: () => { const id = activeTabRootId(); if (id) void closeTab(id); },
        onReopenClosedTab: () => void reopenLastClosedTab(),
        onNextTab: () => void switchTabRelative(1),
        onPrevTab: () => void switchTabRelative(-1),
        onOpenAllSessions: () => toggleAllSessionsModal('all'),
        onOpenProjects: () => toggleAllSessionsModal('all'),
        onSwitchTabIndex: (index) => void switchTabByIndex(index),
      });
      return (
        <div class="app">
          <canvas class="sky-backdrop" />
          <TitleBar tabs={<SessionTabs />} />
          <div class="app-body">
            <Sidebar onOpenSettings={() => {}} onOpenUpdate={() => {}} onOpenInbox={() => {}} />
            <main id="content-pane" style={{ flex: 1, 'min-width': 0 }}>
              <div id="active-id">{state.currentId || 'HOME'}</div>
            </main>
          </div>
        </div>
      );
    }

    render(() => <TestApp />, document.getElementById('root'));
  `);

  server = await createServer({
    optimizeDeps: { entries: [`${name}.html`] },
    server: { host: '127.0.0.1', port: 5198, strictPort: false },
  });
  await server.listen();
  browser = await chromium.launch({ channel: 'msedge', headless: true });
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
  const page = await context.newPage();
  page.setDefaultTimeout(8000);
  const errors = [];
  const warnings = [];
  page.on('pageerror', (err) => errors.push(err.message));
  page.on('console', (msg) => {
    if (msg.type() === 'warning' || msg.type() === 'error') {
      const txt = msg.text();
      if (/STRICT_READ_UNTRACKED|EFFECT_RELAY_TEAR/.test(txt)) warnings.push(txt);
    }
  });

  await page.addInitScript(() => {
    window.__bgCalls = [];
    window.__cancelled = [];
    window.__maximizeCalls = 0;
    window.__minimizeCalls = 0;
    let isMax = false;
    localStorage.clear();
    const threadsById = {};
    window.__seedThreads = (list) => {
      for (const t of list) threadsById[t.id] = { ...t, items: [] };
    };
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main' } },
      transformCallback: () => 0,
      unregisterCallback: () => {},
      invoke: async (cmd, args) => {
        if (cmd === 'plugin:app|version') return '0.1.809';
        if (cmd === 'set_window_background_color') {
          window.__bgCalls.push(args);
          return null;
        }
        if (cmd === 'minimize_window') {
          window.__minimizeCalls += 1;
          return null;
        }
        if (cmd === 'toggle_window_maximize') {
          window.__maximizeCalls += 1;
          isMax = !isMax;
          return isMax;
        }
        if (cmd === 'get_thread_view' || cmd === 'get_thread') {
          return threadsById[args.threadId] || { id: args.threadId, title: args.threadId, cwd: 'D:/proj/nova', agentKind: 'lyra', createdAt: 1, updatedAt: 1, items: [] };
        }
        if (cmd === 'set_thread_unread') return null;
        if (cmd === 'cancel_turn') { window.__cancelled.push(args.threadId); return null; }
        if (cmd === 'list_worktrees') return [{ id: 'wt1', repo: 'D:/proj/nova', path: 'D:/wt/fix-login', branch: 'fix/login', threadId: 't1', createdAt: 1 }];
        if (cmd === 'list_branches') return { current: 'develop', branches: ['develop', 'main'] };
        if (cmd === 'search_threads') return [{ threadId: 't2', titleHit: true, hits: [{ itemId: 1, snippet: 'API 重构方案' }], total: 1 }];
        if (cmd === 'rename_thread') return null;
        return null;
      },
    };
  });

  await page.goto(`${server.resolvedUrls.local[0]}${name}.html`, { waitUntil: 'domcontentloaded', timeout: 90000 });

  // Seed multi-project threads including worktree, stage child, running, waiting permission, and unread.
  await page.evaluate(() => {
    const now = Date.now();
    const list = [
      { id: 't1', title: '修复登录', cwd: 'D:/wt/fix-login', worktree: { repo: 'D:/proj/nova', path: 'D:/wt/fix-login', branch: 'fix/login' }, agentKind: 'lyra', model: 'gpt-5', createdAt: now - 5000, updatedAt: now - 1000, running: true, starred: false, unreadTurns: 0 },
      { id: 't1-stage', parentThreadId: 't1', stageSourceThreadId: 't1', title: '[Stage] 回归验证', cwd: 'D:/wt/fix-login', agentKind: 'lyra', createdAt: now - 2000, updatedAt: now - 500, running: false, starred: false, unreadTurns: 1 },
      { id: 't2', title: 'API 重构', cwd: 'D:/proj/api-server', agentKind: 'lyra', model: 'local-codex/gpt-5', createdAt: now - 4000, updatedAt: now - 2000, running: false, starred: true, unreadTurns: 2 },
      { id: 't3', title: '反重力调试', cwd: 'D:/proj/nova', agentKind: 'lyra', terminalThread: true, terminalConfig: { mode: 'antigravity', initCommand: 'agy', shell: '', args: [] }, createdAt: now - 3000, updatedAt: now - 3000, running: false, starred: false, unreadTurns: 0 },
    ];
    window.__seedThreads(list);
    window.__setState((s) => {
      s.threads = list;
      s.projects = [{ path: 'D:/proj/nova' }, { path: 'D:/proj/api-server' }];
      s.running = { t1: true };
      s.unreadTurns = { 't1-stage': 1, t2: 2 };
      s.currentId = 't1';
      s.cwd = 'D:/wt/fix-login';
      s.title = '修复登录';
    });
    window.__workspaceOpen = false;
    window.__bridgeEvents = [];
    const syncBridge = () => {
      window.__registerBridge({
        threadId: 't1',
        kind: 'chat',
        modelLabel: 'gpt-5',
        cliLabel: 'Lyra',
        tokensLabel: '630.3k tokens · $0.0168',
        worldlineCount: 3,
        worldlineOpen: false,
        canWorldline: true,
        toggleWorldline: () => window.__bridgeEvents.push('worldline'),
        canShare: true,
        openShare: () => window.__bridgeEvents.push('flow'),
        canFork: true,
        forkSession: () => window.__bridgeEvents.push('fork'),
        exportSession: () => window.__bridgeEvents.push('export'),
        canToggleWorkspace: true,
        workspaceOpen: window.__workspaceOpen,
        toggleWorkspace: () => {
          window.__workspaceOpen = !window.__workspaceOpen;
          window.__bridgeEvents.push('workspace');
          syncBridge();
        },
      });
    };
    syncBridge();
  });

  // 1. Verify 52px narrow rail: Folder button removed, Search button moved to left rail, top-right Search & Activity removed
  const contentBox = await page.locator('#content-pane').boundingBox();
  assert.equal(Math.round(contentBox.x), 52, 'main content starts right after 52px icon rail');
  assert.equal(await page.locator('.sidebar-rail button[aria-label="搜索全部会话"]').count(), 1, 'Search button lives in left icon rail');
  assert.equal(await page.locator('.sidebar-rail button[aria-label="项目与会话"]').count(), 0, 'Folder button removed from left rail');
  assert.equal(await page.locator('.sidebar-rail button[aria-label="会话管理"]').count(), 0, 'duplicate Layers rail button removed');
  assert.equal(await page.locator('.sidebar-rail button[aria-label="活动任务"]').count(), 0, 'duplicate rail Activity button removed');

  // 1b. Verify top-right Search & Activity buttons are removed, and native minimize/maximize commands are wired.
  assert.equal(await page.locator('.session-tabs-tools button[aria-label="搜索全部会话"]').count(), 0, 'top-right Search button moved out of titlebar');
  assert.equal(await page.locator('.session-tabs-tools button[aria-label="活动任务"]').count(), 0, 'top-right Activity button removed');
  await page.locator('button[aria-label="最小化"]').click();
  assert.equal(await page.evaluate(() => window.__minimizeCalls), 1, 'titlebar minimize uses native minimize_window');
  await page.locator('button[aria-label="最大化"]').click();
  await page.locator('button[aria-label="还原"]').waitFor();
  assert.equal(await page.evaluate(() => window.__maximizeCalls), 1, 'titlebar maximize uses native toggle_window_maximize');

  // 2. Open t2 and t3 as tabs, verify Project Tab Groups (t1 & t3 grouped under nova, t2 under api-server)
  await page.evaluate(() => {
    window.__setState((s) => { s.currentId = 't2'; s.title = 'API 重构'; s.cwd = 'D:/proj/api-server'; });
  });
  await page.evaluate(() => {
    window.__setState((s) => { s.currentId = 't3'; s.title = '反重力调试'; s.cwd = 'D:/proj/nova'; });
  });
  await page.locator('.session-tab').nth(2).waitFor();
  assert.equal(await page.locator('.session-tab').count(), 3, 'three cross-project root tabs open; stage stays nested under t1');
  assert.equal(await page.locator('.chrome-tab-group').count(), 2, 'tabs automatically grouped into two project groups');
  assert.equal(await page.locator('.chrome-tab-group-dot').count(), 2, 'each group pill renders its refined color dot');
  const paletteCheck = await page.evaluate(() => {
    const prev = document.documentElement.dataset.theme;
    const readPalette = (theme) => {
      document.documentElement.dataset.theme = theme;
      const cs = getComputedStyle(document.documentElement);
      return Array.from({ length: 8 }, (_, i) => cs.getPropertyValue(`--tab-group-c${i}`).trim().toLowerCase());
    };
    const res = {
      inkDark: readPalette('ink-dark'),
      steinsGate: readPalette('steins-gate'),
      haibaraLight: readPalette('haibara-light'),
      gujianLight: readPalette('gujian-light'),
      rainbow: readPalette('rainbow'),
    };
    if (prev) document.documentElement.dataset.theme = prev;
    else delete document.documentElement.dataset.theme;
    return res;
  });
  for (const [themeName, colors] of Object.entries(paletteCheck)) {
    assert.equal(new Set(colors).size, 8, `${themeName} defines 8 distinct colorful tab group hues`);
    assert.ok(!colors.includes('#d93025'), `${themeName} excludes harsh Google alarm red`);
  }
  assert.notDeepEqual(paletteCheck.inkDark, paletteCheck.steinsGate, 'warm dark themes adapt palette to theme mood');
  assert.notDeepEqual(paletteCheck.haibaraLight, paletteCheck.gujianLight, 'light theme families adapt palette to theme mood');
  const novaGroup = page.locator('.chrome-tab-group[data-group-key="D:/proj/nova"]');
  assert.equal(await novaGroup.locator('.session-tab').count(), 2, 'same-project tabs (t1 worktree + t3) live in one group');
  assert.equal(await page.locator('.session-tab[data-tab-id="t1"] .session-tab-sub-badge').textContent(), '+1', 'stage badge appears on root tab');
  assert.equal(await page.locator('.session-tab[data-tab-id="t2"] .session-tab-unread').textContent(), '2', 'unread badge shown on t2 tab');

  // 2a. Verify expanded group pill is a top-edge corner badge (occupies ZERO horizontal width next to tabs)
  const cornerBadgeCheck = await page.evaluate(() => {
    const group = document.querySelector('.chrome-tab-group');
    const pill = group.querySelector('.chrome-tab-group-pill');
    const firstTab = group.querySelector('.session-tab');
    const pr = pill.getBoundingClientRect();
    const tr = firstTab.getBoundingClientRect();
    return { pillBottom: pr.bottom, tabTop: tr.top, pillHeight: pr.height, alignedLeft: Math.abs(pr.left - tr.left) < 12 };
  });
  assert.ok(cornerBadgeCheck.pillHeight <= 16, `expanded group badge is compact corner tag (h=${cornerBadgeCheck.pillHeight})`);
  assert.ok(cornerBadgeCheck.pillBottom <= cornerBadgeCheck.tabTop + 1, 'corner badge sits above tab row without consuming horizontal tab width');
  assert.ok(cornerBadgeCheck.alignedLeft, 'corner badge aligns cleanly above first tab of group');

  // 2b. Verify ZERO layout shift when switching tabs: every tab, group container, and + button keep exact (x, y, width, height)!
  const measureStripRects = () => page.evaluate(() => {
    const snap = (el) => {
      const r = el.getBoundingClientRect();
      return { x: Math.round(r.x * 100) / 100, y: Math.round(r.y * 100) / 100, w: Math.round(r.width * 100) / 100, h: Math.round(r.height * 100) / 100 };
    };
    return {
      tabs: Array.from(document.querySelectorAll('.session-tab')).map((el) => [el.getAttribute('data-tab-id'), snap(el)]),
      groups: Array.from(document.querySelectorAll('.chrome-tab-group')).map((el) => [el.getAttribute('data-group-key'), snap(el)]),
      addBtn: snap(document.querySelector('.session-tabs-new')),
      activeBg: getComputedStyle(document.querySelector('.session-tab.active')).backgroundColor,
      inactiveBg: getComputedStyle(document.querySelector('.session-tab:not(.active)')).backgroundColor,
    };
  });
  const rectsBeforeSwitch = await measureStripRects();
  assert.notEqual(rectsBeforeSwitch.activeBg, rectsBeforeSwitch.inactiveBg, 'active tab remains clearly visually distinct from inactive tab');
  await page.locator('.session-tab[data-tab-id="t1"]').dispatchEvent('mousedown', { button: 0 });
  await page.waitForFunction(() => document.querySelector('#active-id')?.textContent === 't1');
  const rectsAfterSwitch = await measureStripRects();
  assert.deepEqual(rectsAfterSwitch.tabs, rectsBeforeSwitch.tabs, 'switching tabs causes ZERO (0px) position/size shift on any tab');
  assert.deepEqual(rectsAfterSwitch.groups, rectsBeforeSwitch.groups, 'switching tabs causes ZERO (0px) position/size shift on any group');
  assert.deepEqual(rectsAfterSwitch.addBtn, rectsBeforeSwitch.addBtn, 'switching tabs causes ZERO (0px) shift on the + button');
  await page.locator('.session-tab[data-tab-id="t3"]').dispatchEvent('mousedown', { button: 0 });
  await page.waitForFunction(() => document.querySelector('#active-id')?.textContent === 't3');

  // 2c. Click Chrome group pill to collapse & expand; right-click opens group context menu
  await novaGroup.locator('.chrome-tab-group-pill').click();
  await page.waitForFunction(() => document.querySelector('.chrome-tab-group[data-group-key="D:/proj/nova"]')?.classList.contains('collapsed'));
  assert.equal(await novaGroup.locator('.session-tab').count(), 0, 'collapsed Chrome group hides its inner tabs');
  assert.equal(await novaGroup.locator('.chrome-tab-group-count').textContent(), '2', 'collapsed pill shows tab count');
  await novaGroup.locator('.chrome-tab-group-pill').click({ button: 'right' });
  await page.locator('.group-ctx-menu').waitFor();
  await page.locator('.group-ctx-menu').getByRole('button', { name: '展开分组' }).click();
  await page.waitForFunction(() => document.querySelectorAll('.chrome-tab-group[data-group-key="D:/proj/nova"] .session-tab').length === 2);

  // 3. Test Alt+1 shortcut -> activates first visual tab (t1, inside nova group)
  await page.keyboard.press('Alt+1');
  await page.waitForFunction(() => document.querySelector('#active-id')?.textContent === 't1');

  // 3b. Verify top-bar right-side workspace toggle button & tab context menu actions (Flow / Fork / 导出 / 右侧栏)
  const wsBtn = page.locator('.session-tabs-tools button[aria-label="打开右侧栏"]');
  await wsBtn.waitFor();
  await wsBtn.click();
  await page.locator('.session-tabs-tools button[aria-label="收起右侧栏"]').waitFor();
  await page.locator('.session-tab[data-tab-id="t1"]').click({ button: 'right' });
  await page.locator('.tab-ctx-menu').waitFor();
  await page.locator('.tab-ctx-menu').getByRole('button', { name: '线索与 Flow 分享' }).click();
  assert.deepEqual(await page.evaluate(() => window.__bridgeEvents), ['workspace', 'flow']);

  // 4. Test Ctrl+Tab -> cycles in visual order (t1 -> t3 inside nova group -> t2 in api-server group)
  // Also assert ZERO DOM teardown: tab & group DOM nodes keep exact element identity across tab switches!
  const beforeSwitchNodes = await page.evaluate(() => {
    window.__t1Node = document.querySelector('.session-tab[data-tab-id="t1"]');
    window.__novaGroupNode = document.querySelector('.chrome-tab-group[data-group-key="D:/proj/nova"]');
    return !!(window.__t1Node && window.__novaGroupNode);
  });
  assert.equal(beforeSwitchNodes, true);
  await page.keyboard.press('Control+Tab');
  await page.waitForFunction(() => document.querySelector('#active-id')?.textContent === 't3');
  await page.keyboard.press('Control+Tab');
  await page.waitForFunction(() => document.querySelector('#active-id')?.textContent === 't2');
  const reusedDom = await page.evaluate(() => ({
    sameTab: document.querySelector('.session-tab[data-tab-id="t1"]') === window.__t1Node,
    sameGroup: document.querySelector('.chrome-tab-group[data-group-key="D:/proj/nova"]') === window.__novaGroupNode,
  }));
  assert.deepEqual(reusedDom, { sameTab: true, sameGroup: true }, 'switching open tabs reuses tab & group DOM nodes without tearing down');

  // 5. Pin t2 via context menu & verify pinned tab moves to .chrome-pinned-zone at index 0
  await page.locator('.session-tab[data-tab-id="t2"]').click({ button: 'right' });
  await page.locator('.tab-ctx-menu').waitFor();
  await page.locator('.tab-ctx-menu').getByRole('button', { name: '固定标签' }).click();
  await page.waitForFunction(() => document.querySelectorAll('.chrome-pinned-zone .session-tab')[0]?.getAttribute('data-tab-id') === 't2');
  assert.equal(await page.locator('.session-tab[data-tab-id="t2"]').evaluate((el) => el.classList.contains('pinned')), true);
  assert.equal(await page.locator('.chrome-tab-group').count(), 1, 'pinning sole tab removes empty project group');

  // 6. Close unpinned tab t3 with button -> tab closes, thread remains intact in store
  await page.locator('.session-tab[data-tab-id="t3"] .session-tab-close').click({ force: true });
  assert.equal(await page.locator('.session-tab').count(), 2);
  assert.equal(await page.evaluate(() => window.__state.threads.some((t) => t.id === 't3')), true, 'closing tab does not delete thread');

  // 7. Reopen closed tab with Ctrl+Shift+T
  await page.keyboard.press('Control+Shift+T');
  await page.waitForFunction(() => document.querySelectorAll('.session-tab').length === 3);

  // 8. Click left rail Search icon -> opens Search / All-Sessions Modal with Up/Down/Enter keyboard selection!
  await page.locator('.sidebar-rail button[aria-label="搜索全部会话"]').click();
  const searchModal = page.locator('.session-search-modal');
  await searchModal.waitFor();
  assert.equal(await page.locator('.folder-manager-modal').count(), 0, 'legacy Folder manager dialog completely removed');
  assert.ok(await page.locator('.session-manager-tabs').isVisible());

  // Verify initial keyboard highlight + ArrowDown/ArrowUp navigation + Enter opens the highlighted session
  await page.waitForFunction(() => document.querySelectorAll('.session-search-modal .kbd-selected').length === 1);
  const firstSearchTitle = await page.locator('.session-search-modal .kbd-selected .session-search-title-text').textContent();
  await page.keyboard.press('ArrowDown');
  const secondSearchTitle = await page.locator('.session-search-modal .kbd-selected .session-search-title-text').textContent();
  assert.notEqual(secondSearchTitle, firstSearchTitle, 'ArrowDown moves selection to next session row in Search modal');
  await page.keyboard.press('ArrowUp');
  assert.equal(await page.locator('.session-search-modal .kbd-selected .session-search-title-text').textContent(), firstSearchTitle, 'ArrowUp moves selection back');
  await page.keyboard.press('ArrowDown');
  await page.keyboard.press('Enter');
  await searchModal.waitFor({ state: 'hidden' });

  // 9. Press Ctrl+P -> also opens Search modal; typing query supports ArrowDown/ArrowUp across search hits & snippets!
  await page.keyboard.press('Control+p');
  await searchModal.waitFor();
  await page.locator('.session-search-input input').fill('API');
  await page.locator('.session-search-snippet').first().waitFor();
  await page.waitForFunction(() => document.querySelector('.session-search-modal .kbd-selected')?.classList.contains('session-search-title'));
  await page.keyboard.press('ArrowDown');
  await page.waitForFunction(() => document.querySelector('.session-search-modal .kbd-selected')?.classList.contains('session-search-snippet'));
  await page.keyboard.press('Enter');
  await searchModal.waitFor({ state: 'hidden' });
  await page.waitForFunction(() => document.querySelector('#active-id')?.textContent === 't2');

  // 10. Press Ctrl+K -> opens Search modal, Escape closes it cleanly
  await page.keyboard.press('Control+k');
  await searchModal.waitFor();
  await page.keyboard.press('Escape');
  await searchModal.waitFor({ state: 'hidden' });

  // 11. Multi-directory tightening (recent 5 + expand/collapse per project + collapse-all) & single-project filter override
  await page.evaluate(() => {
    const now = Date.now();
    window.__setState((s) => {
      const extra = Array.from({ length: 5 }, (_, i) => ({
        id: `t-extra-${i}`,
        title: `Nova 历史会话 ${i + 1}`,
        cwd: 'D:/proj/nova',
        agentKind: 'lyra',
        createdAt: now - 10000 - i * 1000,
        updatedAt: now - 10000 - i * 1000,
        running: false,
        starred: false,
        unreadTurns: 0,
      }));
      s.threads = [...s.threads, ...extra];
    });
  });
  await page.keyboard.press('Control+k');
  await searchModal.waitFor();
  const novaModalGroup = searchModal.locator('.session-manager-group[data-project-group="D:/proj/nova"]');
  assert.equal(await novaModalGroup.locator('.session-manager-row').count(), 5, 'multi-directory Search modal limits each project to 5 recent sessions');
  const expandMoreBtn = novaModalGroup.locator('.session-manager-group-more');
  assert.equal((await expandMoreBtn.textContent())?.trim(), '展开其余 2 个会话');
  await expandMoreBtn.click();
  assert.equal(await novaModalGroup.locator('.session-manager-row').count(), 7, 'clicking expand-more reveals remaining sessions in that project');
  assert.equal((await expandMoreBtn.textContent())?.trim(), '收起');
  await expandMoreBtn.click();
  assert.equal(await novaModalGroup.locator('.session-manager-row').count(), 5, 'clicking collapse-more tightens back to 5 sessions');

  // Collapse project group via header click -> hides its rows and keeps keyboard selection on remaining visible group
  const novaHead = novaModalGroup.locator('.session-manager-group-head');
  await novaHead.click();
  assert.equal(await novaHead.getAttribute('aria-expanded'), 'false', 'clicking group header folds the project');
  assert.equal(await novaModalGroup.locator('.session-manager-row').count(), 0, 'folded project hides its session rows');
  await page.waitForFunction(() => document.querySelector('.session-search-modal .kbd-selected .session-search-title-text')?.textContent === 'API 重构');

  // Collapse-all & Expand-all toggle
  const collapseAllBtn = searchModal.locator('.session-manager-collapse-all');
  await collapseAllBtn.click();
  assert.equal((await collapseAllBtn.textContent())?.trim(), '全部展开');
  assert.equal(await searchModal.locator('.session-manager-row').count(), 0, 'collapse-all folds all project groups');
  await collapseAllBtn.click();
  assert.equal((await collapseAllBtn.textContent())?.trim(), '全部折叠');
  assert.equal(await novaModalGroup.locator('.session-manager-row').count(), 5, 'expand-all restores all project groups');

  // Fold nova again, close modal, then open single-project view via tab group context menu -> must show all 7 sessions uncollapsed!
  await novaHead.click();
  await page.keyboard.press('Escape');
  await searchModal.waitFor({ state: 'hidden' });

  // Group context menu "查看此项目全部会话" opens Search modal pre-filtered to that project
  await novaGroup.locator('.chrome-tab-group-pill').click({ button: 'right' });
  await page.locator('.group-ctx-menu').waitFor();
  await page.locator('.group-ctx-menu').getByRole('button', { name: '查看此项目全部会话' }).click();
  await searchModal.waitFor();
  await page.locator('.session-search-proj-bar').waitFor();
  assert.equal(await novaModalGroup.locator('.session-manager-row').count(), 7, 'single-project filter overrides collapsed state and shows all sessions without 5-item cap');
  await page.keyboard.press('Escape');
  await searchModal.waitFor({ state: 'hidden' });

  // 13. Verify resize flicker fix: html bg synced, canvas contain stays stable without toggling strict
  const initialBgCalls = await page.evaluate(() => window.__bgCalls.length);
  assert.ok(initialBgCalls >= 1, 'native window background synced on boot');
  const containBefore = await page.locator('.sky-backdrop').evaluate((el) => getComputedStyle(el).contain);
  await page.setViewportSize({ width: 1120, height: 740 });
  const containDuring = await page.locator('.sky-backdrop').evaluate((el) => getComputedStyle(el).contain);
  assert.equal(containDuring, containBefore, 'canvas contain does not toggle dynamically during resize');
  assert.equal(await page.evaluate(() => window.__bgCalls.length), initialBgCalls, 'resize does not spam native set_window_background_color');

  assert.deepEqual(warnings, [], `unexpected Solid 2 reactivity warnings: ${warnings.join('; ')}`);
  assert.deepEqual(errors, [], `unexpected page errors: ${errors.join('; ')}`);

  // 14. Verify tab persistence across app restart: saved open/pinned tabs MUST survive empty initial state.threads on boot!
  const savedSnapshot = await page.evaluate(() => ({
    open: JSON.parse(localStorage.getItem('fd:sessionTabs') || '[]'),
    pinned: JSON.parse(localStorage.getItem('fd:pinnedSessionTabs') || '[]'),
  }));
  assert.equal(savedSnapshot.open.length, 3, 'three open tabs persisted in localStorage before restart');
  assert.deepEqual(savedSnapshot.pinned, ['t2'], 'pinned tab persisted in localStorage before restart');

  const restartedPage = await context.newPage();
  const restartErrors = [];
  restartedPage.on('pageerror', (err) => restartErrors.push(err.message));
  await restartedPage.addInitScript(() => {
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main' } },
      transformCallback: () => 0,
      unregisterCallback: () => {},
      invoke: async (cmd) => (cmd === 'plugin:app|version' ? '0.1.809' : null),
    };
  });
  await restartedPage.goto(`${server.resolvedUrls.local[0]}${name}.html`, { waitUntil: 'domcontentloaded', timeout: 90000 });
  // Wait a beat while state.threads is STILL [] (simulating async refreshThreads on startup)
  await restartedPage.waitForTimeout(80);
  const stillIntactDuringEmptyBoot = await restartedPage.evaluate(() =>
    JSON.parse(localStorage.getItem('fd:sessionTabs') || '[]'),
  );
  assert.equal(stillIntactDuringEmptyBoot.length, 3, 'saved tabs must NOT be wiped while state.threads is empty on boot');
  // Now hydrate state.threads -> all 3 saved tabs & pinned tab must appear!
  await restartedPage.evaluate(() => {
    const now = Date.now();
    window.__setState((s) => {
      s.threads = [
        { id: 't1', title: '修复登录', cwd: 'D:/proj/nova', agentKind: 'lyra', createdAt: now - 5000, updatedAt: now - 1000, running: false, starred: false, unreadTurns: 0 },
        { id: 't2', title: 'API 重构', cwd: 'D:/proj/api-server', agentKind: 'lyra', createdAt: now - 4000, updatedAt: now - 2000, running: false, starred: true, unreadTurns: 0 },
        { id: 't3', title: '反重力调试', cwd: 'D:/proj/nova', agentKind: 'lyra', createdAt: now - 3000, updatedAt: now - 3000, running: false, starred: false, unreadTurns: 0 },
      ];
    });
  });
  await restartedPage.locator('.session-tab').nth(2).waitFor();
  assert.equal(await restartedPage.locator('.session-tab').count(), 3, 'all 3 saved open tabs restored after restart');
  assert.equal(await restartedPage.locator('.chrome-pinned-zone .session-tab[data-tab-id="t2"]').count(), 1, 'pinned tab restored after restart');
  assert.deepEqual(restartErrors, []);
  await restartedPage.close();

  console.log('Chrome tab groups, zero-teardown switching, persistence across restart, single Folder modal, and resize stability all passed!');
} finally {
  await browser?.close();
  await server?.close();
  await Promise.all([`${name}.html`, `${name}.tsx`].map((p) => rm(p, { force: true })));
}
