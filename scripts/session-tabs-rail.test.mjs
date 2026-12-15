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
      openAllSessionsModal,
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
    window.__openAllSessions = openAllSessionsModal;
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
        if (cmd === 'set_thread_starred') {
          window.__starredCalls = window.__starredCalls || [];
          window.__starredCalls.push(args);
          return null;
        }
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
    window.__syncChatBridge = syncBridge;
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

  // 2b-2. Verify ZERO width shift when tabs are compressed (<200px) and active session toggles canToggleWorkspace (ChatView <-> TerminalSessionView)
  await page.setViewportSize({ width: 760, height: 800 });
  await page.evaluate(() => window.__syncChatBridge());
  const compressedWithWsBtn = await page.evaluate(() => {
    const snap = (el) => {
      const r = el.getBoundingClientRect();
      return { x: Math.round(r.x * 100) / 100, y: Math.round(r.y * 100) / 100, w: Math.round(r.width * 100) / 100, h: Math.round(r.height * 100) / 100 };
    };
    const ws = document.querySelector('.session-tabs-workspace-btn');
    return {
      tabs: Array.from(document.querySelectorAll('.session-tab')).map((el) => [el.getAttribute('data-tab-id'), snap(el)]),
      groups: Array.from(document.querySelectorAll('.chrome-tab-group')).map((el) => [el.getAttribute('data-group-key'), snap(el)]),
      addBtn: snap(document.querySelector('.session-tabs-new')),
      tools: snap(document.querySelector('.session-tabs-tools')),
      wsVisibility: getComputedStyle(ws).visibility,
    };
  });
  assert.equal(compressedWithWsBtn.wsVisibility, 'visible', 'workspace button is visible for chat session');
  assert.ok(
    compressedWithWsBtn.tabs.every(([, r]) => r.w >= 60 && r.w < 200),
    `expected compressed tab widths between 60px and 200px, got ${compressedWithWsBtn.tabs.map(([, r]) => r.w).join(', ')}`,
  );
  await page.evaluate(() => {
    window.__registerBridge({
      threadId: 't3',
      kind: 'terminal',
      cliLabel: 'Antigravity CLI',
      modelLabel: '',
      worldlineCount: 0,
      worldlineOpen: false,
      canWorldline: true,
    });
  });
  const compressedWithoutWsBtn = await page.evaluate(() => {
    const snap = (el) => {
      const r = el.getBoundingClientRect();
      return { x: Math.round(r.x * 100) / 100, y: Math.round(r.y * 100) / 100, w: Math.round(r.width * 100) / 100, h: Math.round(r.height * 100) / 100 };
    };
    const ws = document.querySelector('.session-tabs-workspace-btn');
    return {
      tabs: Array.from(document.querySelectorAll('.session-tab')).map((el) => [el.getAttribute('data-tab-id'), snap(el)]),
      groups: Array.from(document.querySelectorAll('.chrome-tab-group')).map((el) => [el.getAttribute('data-group-key'), snap(el)]),
      addBtn: snap(document.querySelector('.session-tabs-new')),
      tools: snap(document.querySelector('.session-tabs-tools')),
      wsVisibility: getComputedStyle(ws).visibility,
      wsPointerEvents: getComputedStyle(ws).pointerEvents,
      wsDisabled: ws.disabled,
      wsAriaHidden: ws.getAttribute('aria-hidden'),
    };
  });
  assert.equal(compressedWithoutWsBtn.wsVisibility, 'hidden', 'workspace button keeps placeholder visibility:hidden for terminal session');
  assert.equal(compressedWithoutWsBtn.wsPointerEvents, 'none', 'placeholder workspace button does not intercept pointer events');
  assert.equal(compressedWithoutWsBtn.wsDisabled, true, 'placeholder workspace button is disabled');
  assert.equal(compressedWithoutWsBtn.wsAriaHidden, 'true', 'placeholder workspace button is hidden from assistive tech');
  assert.deepEqual(compressedWithoutWsBtn.tools, compressedWithWsBtn.tools, 'tools bar keeps exact same rect when workspace button becomes placeholder');
  assert.deepEqual(compressedWithoutWsBtn.tabs, compressedWithWsBtn.tabs, 'compressed tabs keep ZERO (0px) width/position shift across chat <-> terminal switch');
  assert.deepEqual(compressedWithoutWsBtn.groups, compressedWithWsBtn.groups, 'groups keep ZERO (0px) width/position shift across chat <-> terminal switch');
  assert.deepEqual(compressedWithoutWsBtn.addBtn, compressedWithWsBtn.addBtn, '+ button keeps ZERO (0px) shift across chat <-> terminal switch');
  await page.evaluate(() => window.__syncChatBridge());
  await page.setViewportSize({ width: 1280, height: 800 });

  // 2b-3. Chrome-style multi-group crowding, progressive compaction & overflow:
  // 7 tabs in Group 1 (last tab with worktree branch, matching user report) + 1 active tab in Group 2,
  // followed by 3-group 14-tab extreme crowding reaching Chrome's 60px tight tier + horizontal scroll.
  await page.evaluate(async () => {
    const now = Date.now();
    const extra = Array.from({ length: 5 }, (_, i) => ({
      id: `t-crowd-${i}`,
      title: i === 4 ? 'Branch 调试分支' : `拥挤标签 ${i + 1}`,
      cwd: i === 4 ? 'D:/wt/release' : 'D:/proj/nova',
      ...(i === 4 ? { worktree: { repo: 'D:/proj/nova', path: 'D:/wt/release', branch: 'release/v2' } } : {}),
      agentKind: 'lyra',
      createdAt: now - 6000 - i * 100,
      updatedAt: now - 6000 - i * 100,
      running: false,
      starred: false,
      unreadTurns: 0,
    }));
    window.__seedThreads(extra);
    window.__setState((s) => { s.threads = [...s.threads, ...extra]; });
    for (const item of extra) {
      window.__setState((s) => { s.currentId = item.id; s.title = item.title; s.cwd = item.cwd; });
      await new Promise((r) => setTimeout(r, 0));
    }
    // Activate Group 2's single tab (t2)
    window.__setState((s) => { s.currentId = 't2'; s.title = 'API 重构'; s.cwd = 'D:/proj/api-server'; });
  });
  await page.waitForFunction(() => document.querySelectorAll('.session-tab').length === 8);

  // At both 1120px (~96px/tab) and 960px (~76px/tab), all 8 tabs fit cleanly without overlap and hover × is directly clickable
  for (const vpWidth of [1120, 960]) {
    await page.setViewportSize({ width: vpWidth, height: 800 });
    await page.waitForTimeout(60);
    await page.evaluate(() => {
      const strip = document.querySelector('.session-tab-strip');
      if (strip) strip.scrollLeft = strip.scrollWidth;
    });
    await page.waitForTimeout(40);
    const lastNovaTab = page.locator('.chrome-tab-group[data-group-key="D:/proj/nova"] .session-tab').last();
    await lastNovaTab.hover();
    const crowdCheck = await page.evaluate(() => {
      const g1 = document.querySelector('.chrome-tab-group[data-group-key="D:/proj/nova"]');
      const g2 = document.querySelector('.chrome-tab-group[data-group-key="D:/proj/api-server"]');
      const g1Tabs = Array.from(g1.querySelectorAll('.session-tab'));
      const g2Tabs = Array.from(g2.querySelectorAll('.session-tab'));
      const g1Rect = g1.getBoundingClientRect();
      const g2Rect = g2.getBoundingClientRect();
      const lastTab = g1Tabs[g1Tabs.length - 1];
      const lastTabRect = lastTab.getBoundingClientRect();
      const closeBtn = lastTab.querySelector('.session-tab-close');
      const closeRect = closeBtn.getBoundingClientRect();
      const hitEl = document.elementFromPoint(closeRect.left + closeRect.width / 2, closeRect.top + closeRect.height / 2);
      const branchEl = lastTab.querySelector('.session-tab-branch');
      const addRect = document.querySelector('.session-tabs-new').getBoundingClientRect();
      return {
        allWidths: [...g1Tabs, ...g2Tabs].map((el) => Math.round(el.getBoundingClientRect().width * 10) / 10),
        g1Right: g1Rect.right,
        g2Left: g2Rect.left,
        lastTabRight: lastTabRect.right,
        closeRight: closeRect.right,
        closeOpacity: Number(getComputedStyle(closeBtn).opacity),
        closeHitSelf: !!hitEl && (hitEl === closeBtn || closeBtn.contains(hitEl)),
        branchHidden: !branchEl || getComputedStyle(branchEl).display === 'none',
        addBtnVisibleInViewport: addRect.right <= window.innerWidth && addRect.width > 0,
      };
    });
    const minW = Math.min(...crowdCheck.allWidths);
    const maxW = Math.max(...crowdCheck.allWidths);
    assert.ok(maxW - minW <= 1.2, `vp=${vpWidth}: all unpinned tabs across groups keep uniform width (got ${crowdCheck.allWidths.join(', ')})`);
    assert.ok(minW >= 72, `vp=${vpWidth}: 8 tabs comfortably stay >= 72px (min=${minW})`);
    assert.ok(crowdCheck.lastTabRight <= crowdCheck.g1Right - 6, `vp=${vpWidth}: last tab stays inside its group (tabRight=${crowdCheck.lastTabRight}, g1Right=${crowdCheck.g1Right})`);
    assert.ok(crowdCheck.g1Right <= crowdCheck.g2Left + 0.5, `vp=${vpWidth}: Group 1 and Group 2 never overlap (g1Right=${crowdCheck.g1Right}, g2Left=${crowdCheck.g2Left})`);
    assert.equal(crowdCheck.branchHidden, true, `vp=${vpWidth}: compact tab hides worktree branch badge so text never collides`);
    assert.ok(crowdCheck.closeRight <= crowdCheck.lastTabRight && crowdCheck.closeRight <= crowdCheck.g2Left, `vp=${vpWidth}: hovered tab × stays completely inside its tab and clear of Group 2`);
    assert.ok(crowdCheck.closeOpacity > 0.5, `vp=${vpWidth}: hovered tab × is clearly visible`);
    assert.equal(crowdCheck.closeHitSelf, true, `vp=${vpWidth}: hovered tab × is directly clickable via elementFromPoint (not covered by Group 2)`);
    assert.equal(crowdCheck.addBtnVisibleInViewport, true, `vp=${vpWidth}: + new-tab button remains visible outside scroll strip`);
  }

  // 2b-4. 3-group 14-tab stress test (Group 1 = 10, Group 2 = 2, Group 3 = 2) at 860px:
  // Hits Chrome 60px tight floor -> zero group overlap, horizontal scroll activates, inactive hides × (anti-misclick),
  // active keeps icon + clickable × with zero shift on switch!
  await page.evaluate(async () => {
    const now = Date.now();
    const more = [
      ...Array.from({ length: 3 }, (_, i) => ({
        id: `t-crowd-${5 + i}`,
        title: `海量标签 ${i + 1}`,
        cwd: 'D:/proj/nova',
        agentKind: 'lyra',
        createdAt: now - 7000 - i * 100,
        updatedAt: now - 7000 - i * 100,
        running: false,
        starred: false,
        unreadTurns: 0,
      })),
      { id: 't-crowd-8', title: '终止517端口', cwd: 'D:/proj/api-server', agentKind: 'lyra', createdAt: now - 7500, updatedAt: now - 7500, running: false, starred: false, unreadTurns: 0 },
      { id: 't-crowd-9', title: 'Unread Tab 1', cwd: 'D:/proj/vega', agentKind: 'lyra', createdAt: now - 7600, updatedAt: now - 7600, running: false, starred: false, unreadTurns: 0 },
      { id: 't-crowd-10', title: 'Unread Tab 2', cwd: 'D:/proj/vega', agentKind: 'lyra', createdAt: now - 7700, updatedAt: now - 7700, running: false, starred: false, unreadTurns: 0 },
    ];
    window.__seedThreads(more);
    window.__setState((s) => {
      s.projects.push({ path: 'D:/proj/vega' });
      s.threads.push(...more);
    });
    for (const item of more) {
      window.__setState((s) => { s.currentId = item.id; s.title = item.title; s.cwd = item.cwd; });
      await new Promise((r) => setTimeout(r, 0));
    }
  });
  await page.waitForFunction(() => document.querySelectorAll('.session-tab').length === 14);
  await page.setViewportSize({ width: 860, height: 800 });
  await page.waitForTimeout(60);
  await page.evaluate(() => {
    const strip = document.querySelector('.session-tab-strip');
    if (strip) strip.scrollLeft = strip.scrollWidth;
  });
  await page.waitForTimeout(40);
  const tightCheck = await page.evaluate(() => {
    const groups = Array.from(document.querySelectorAll('.chrome-tab-group'));
    const groupRects = groups.map((g) => g.getBoundingClientRect());
    const tabs = Array.from(document.querySelectorAll('.session-tab'));
    const allWidths = tabs.map((el) => Math.round(el.getBoundingClientRect().width * 10) / 10);
    const activeTab = document.querySelector('.session-tab.active');
    const activeRect = activeTab.getBoundingClientRect();
    const activeHasIcon = !!activeTab.querySelector('.session-tab-icon-wrap');
    const activeTitleEl = activeTab.querySelector('.session-tab-title');
    const activeTitleRect = activeTitleEl.getBoundingClientRect();
    const activeTitleDisplay = getComputedStyle(activeTitleEl).display;
    const activeClose = activeTab.querySelector('.session-tab-close');
    const activeCloseRect = activeClose.getBoundingClientRect();
    const activeCloseHit = document.elementFromPoint(
      activeCloseRect.left + activeCloseRect.width / 2,
      activeCloseRect.top + activeCloseRect.height / 2,
    );
    const inactiveTab = document.querySelector('.session-tab:not(.active)');
    const inactiveHasIcon = !!inactiveTab.querySelector('.session-tab-icon-wrap');
    const inactiveCloseDisplay = getComputedStyle(inactiveTab.querySelector('.session-tab-close')).display;
    const strip = document.querySelector('.session-tab-strip');
    const addRect = document.querySelector('.session-tabs-new').getBoundingClientRect();
    return {
      groupCount: groups.length,
      nonOverlappingGroups: groupRects.every((r, idx) => idx === 0 || groupRects[idx - 1].right <= r.left + 0.5),
      tabsInsideGroups: groups.every((g) => {
        const gr = g.getBoundingClientRect();
        return Array.from(g.querySelectorAll('.session-tab')).every((t) => {
          const tr = t.getBoundingClientRect();
          return tr.left >= gr.left + 6 && tr.right <= gr.right - 6;
        });
      }),
      allWidths,
      activeHasIcon,
      inactiveHasIcon,
      activeTitleVisible: activeTitleDisplay !== 'none' && activeTitleRect.width > 12,
      activeTitleClearsClose: activeTitleRect.right <= activeCloseRect.left + 1,
      activeCloseHitSelf: !!activeCloseHit && (activeCloseHit === activeClose || activeClose.contains(activeCloseHit)),
      activeCloseInsideTab: activeCloseRect.right <= activeRect.right,
      inactiveCloseDisplay,
      stripScrolls: strip.scrollWidth > strip.clientWidth + 2,
      addBtnVisible: addRect.right <= window.innerWidth && addRect.width > 0,
    };
  });
  assert.equal(tightCheck.groupCount, 3, 'three project groups rendered');
  assert.equal(tightCheck.nonOverlappingGroups, true, '3 crowded groups never overlap');
  assert.equal(tightCheck.tabsInsideGroups, true, 'all 14 tabs stay strictly inside their own group');
  assert.ok(Math.max(...tightCheck.allWidths) - Math.min(...tightCheck.allWidths) <= 1.2, `all 14 tabs clamp uniformly at 60px (${tightCheck.allWidths.join(', ')})`);
  assert.ok(Math.min(...tightCheck.allWidths) >= 59.5 && Math.max(...tightCheck.allWidths) <= 61, `tabs clamp at 60px floor (got ${tightCheck.allWidths[0]})`);
  assert.equal(tightCheck.activeHasIcon, false, 'unpinned active tab omits type icon to maximize title space');
  assert.equal(tightCheck.inactiveHasIcon, false, 'unpinned inactive tab omits type icon to maximize title space');
  assert.equal(tightCheck.activeTitleVisible, true, 'tight (60px) active tab keeps its title visible instead of hiding it');
  assert.equal(tightCheck.activeTitleClearsClose, true, 'tight active tab title clears × cleanly');
  assert.equal(tightCheck.inactiveCloseDisplay, 'none', 'tight (<72px) inactive tabs hide × to prevent misclick (Chrome behavior)');
  assert.equal(tightCheck.activeCloseHitSelf, true, 'tight (<72px) active tab keeps directly clickable ×');
  assert.equal(tightCheck.activeCloseInsideTab, true, 'tight active tab × stays inside tab bounds');
  assert.equal(tightCheck.stripScrolls, true, '14 tabs trigger smooth horizontal strip scrolling');
  assert.equal(tightCheck.addBtnVisible, true, '+ new-tab button stays pinned outside scroll strip');

  // Clean up the 11 extra crowded tabs so subsequent assertions keep the original 3-tab baseline
  await page.evaluate(async () => {
    const ids = Array.from({ length: 11 }, (_, i) => `t-crowd-${i}`);
    for (const id of ids.reverse()) {
      const btn = document.querySelector(`.session-tab[data-tab-id="${id}"] .session-tab-close`);
      btn?.click();
    }
  });
  await page.evaluate(() => {
    window.__setState((s) => {
      const pi = s.projects.findIndex((p) => p.path === 'D:/proj/vega');
      if (pi >= 0) s.projects.splice(pi, 1);
      for (let i = s.threads.length - 1; i >= 0; i--) {
        if (s.threads[i].id.startsWith('t-crowd-')) s.threads.splice(i, 1);
      }
      s.currentId = 't3';
      s.title = '反重力调试';
      s.cwd = 'D:/proj/nova';
    });
  });
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.waitForFunction(() => document.querySelectorAll('.session-tab').length === 3);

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

  // 3c. Regression: background reactive updates (other tab running / threads list / bridge refresh)
  // between mousedown and mouseup MUST NOT tear down the context menu Portal DOM or swallow clicks.
  await page.locator('.session-tab[data-tab-id="t1"]').click({ button: 'right' });
  await page.locator('.tab-ctx-menu').waitFor();
  const wlItem = page.locator('.tab-ctx-menu button.ctx-item', { hasText: '展开世界线分屏' });
  const wlBox = await wlItem.boundingBox();
  assert.ok(wlBox, 'worldline menu item should be visible');
  await page.evaluate(() => { window.__tabCtxNode = document.querySelector('.tab-ctx-menu'); });
  await page.mouse.move(wlBox.x + wlBox.width / 2, wlBox.y + wlBox.height / 2);
  await page.mouse.down({ button: 'left' });
  await page.evaluate(() => {
    window.__setState((s) => {
      s.running.t3 = true;
      s.threads.push({
        id: 't-bg-tick',
        title: '后台刷新',
        cwd: 'D:/proj/api-server',
        agentKind: 'lyra',
        createdAt: Date.now(),
        updatedAt: Date.now(),
        running: false,
        starred: false,
        unreadTurns: 0,
      });
    });
  });
  await page.waitForTimeout(40);
  const tabCtxSameNode = await page.evaluate(() => document.querySelector('.tab-ctx-menu') === window.__tabCtxNode);
  await page.mouse.up({ button: 'left' });
  await page.locator('.tab-ctx-menu').waitFor({ state: 'hidden' });
  assert.equal(tabCtxSameNode, true, 'tab context menu DOM node must stay intact across background updates');
  assert.deepEqual(await page.evaluate(() => window.__bridgeEvents), ['workspace', 'flow', 'worldline']);

  // Group context menu must likewise survive background thread mutations between mousedown and mouseup.
  await novaGroup.locator('.chrome-tab-group-pill').click({ button: 'right' });
  await page.locator('.group-ctx-menu').waitFor();
  const collapseItem = page.locator('.group-ctx-menu button.ctx-item', { hasText: '折叠分组' });
  const collapseBox = await collapseItem.boundingBox();
  assert.ok(collapseBox, 'group collapse menu item should be visible');
  await page.evaluate(() => { window.__groupCtxNode = document.querySelector('.group-ctx-menu'); });
  await page.mouse.move(collapseBox.x + collapseBox.width / 2, collapseBox.y + collapseBox.height / 2);
  await page.mouse.down({ button: 'left' });
  await page.evaluate(() => {
    window.__setState((s) => {
      s.running.t3 = false;
      const idx = s.threads.findIndex((t) => t.id === 't-bg-tick');
      if (idx >= 0) s.threads.splice(idx, 1);
    });
  });
  await page.waitForTimeout(40);
  const groupCtxSameNode = await page.evaluate(() => document.querySelector('.group-ctx-menu') === window.__groupCtxNode);
  await page.mouse.up({ button: 'left' });
  await page.locator('.group-ctx-menu').waitFor({ state: 'hidden' });
  assert.equal(groupCtxSameNode, true, 'group context menu DOM node must stay intact across background updates');
  await page.waitForFunction(() => document.querySelector('.chrome-tab-group[data-group-key="D:/proj/nova"]')?.classList.contains('collapsed'));
  // Restore expanded state for downstream Ctrl+Tab checks
  await novaGroup.locator('.chrome-tab-group-pill').click();
  await page.waitForFunction(() => document.querySelectorAll('.chrome-tab-group[data-group-key="D:/proj/nova"] .session-tab').length === 2);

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
  assert.equal(await page.locator('.session-tab[data-tab-id="t2"] .session-tab-icon-wrap').count(), 1, 'pinned tab keeps its type icon since it hides the title');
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

  // 10b. Double-tap Alt (Alt + Alt) -> toggles Search modal; Alt+1 combo & slow taps must NOT false-trigger
  await page.keyboard.press('Alt');
  await page.keyboard.press('Alt');
  await searchModal.waitFor();
  await page.keyboard.press('Alt');
  await page.keyboard.press('Alt');
  await searchModal.waitFor({ state: 'hidden' });

  // Solo Alt followed quickly by Alt+1 combo must switch tabs without opening search modal
  await page.keyboard.press('Alt');
  await page.keyboard.down('Alt');
  await page.keyboard.press('Digit1');
  await page.keyboard.up('Alt');
  await page.waitForTimeout(80);
  assert.equal(await searchModal.count(), 0, 'Alt followed by Alt+1 must not trigger Alt+Alt search modal');

  // Slow Alt taps separated by >450ms must not trigger search modal
  await page.keyboard.press('Alt');
  await page.waitForTimeout(460);
  await page.keyboard.press('Alt');
  await page.waitForTimeout(80);
  assert.equal(await searchModal.count(), 0, 'Slow separate Alt taps must not trigger Alt+Alt search modal');

  // Simulated global background Alt+Alt wake (session-shortcut:open-search -> openAllSessionsModal('all')):
  // opens modal with search input focused, and calling it again while already open keeps modal open,
  // resets to "all" tab, and re-focuses & selects any existing search input text instead of closing it.
  await page.evaluate(() => window.__openAllSessions('all'));
  await searchModal.waitFor();
  await page.waitForFunction(() => document.activeElement === document.querySelector('.session-search-input input'));
  await searchModal.locator('.session-manager-tab').nth(1).click();
  await page.evaluate(() => document.activeElement?.blur?.());
  await page.evaluate(() => window.__openAllSessions('all'));
  await page.waitForFunction(() => document.activeElement === document.querySelector('.session-search-input input'));
  const resetTabState = await page.evaluate(() => ({
    modalOpen: !!document.querySelector('.session-search-modal'),
    firstTabActive: document.querySelector('.session-manager-tab')?.classList.contains('active') ?? false,
  }));
  assert.deepEqual(resetTabState, { modalOpen: true, firstTabActive: true }, 'global wake keeps search modal open and switches back to "all" tab');
  await searchModal.locator('.session-search-input input').fill('API');
  await page.evaluate(() => document.activeElement?.blur?.());
  await page.evaluate(() => window.__openAllSessions('all'));
  await page.waitForFunction(() => document.activeElement === document.querySelector('.session-search-input input'));
  const selectedText = await page.evaluate(() => {
    const input = document.querySelector('.session-search-input input');
    return input ? input.value.slice(input.selectionStart ?? 0, input.selectionEnd ?? 0) : '';
  });
  assert.equal(selectedText, 'API', 'global wake re-focuses and selects existing search query for immediate replacement');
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

  // 12. Verify "收藏" (starred) tab displays starred sessions and supports toggling star right in the modal
  const starredTab = searchModal.getByRole('tab', { name: /收藏/ });
  await starredTab.click();
  assert.equal(await starredTab.getAttribute('aria-selected'), 'true');
  assert.equal((await starredTab.textContent())?.trim(), '收藏 (1)');
  assert.equal(await searchModal.locator('.session-manager-row').count(), 1, 'starred tab lists only starred sessions');
  assert.equal(
    await searchModal.locator('.session-manager-row .session-search-title-text').first().textContent(),
    'API 重构',
  );
  // Unstar from the starred tab -> list updates immediately and calls set_thread_starred
  await searchModal.locator('.session-manager-row button[title="取消收藏"]').click();
  assert.equal((await starredTab.textContent())?.trim(), '收藏 (0)');
  assert.equal(await searchModal.locator('.session-manager-row').count(), 0);
  assert.equal((await searchModal.locator('.session-search-empty').textContent())?.trim(), '暂无收藏的会话');
  // Re-star from "全部" tab so subsequent assertions keep t2 starred
  await searchModal.getByRole('tab', { name: /全部/ }).click();
  const apiRow = searchModal.locator('.session-manager-row', { hasText: 'API 重构' });
  await apiRow.locator('button[title="收藏会话"]').click();
  assert.equal((await starredTab.textContent())?.trim(), '收藏 (1)');
  const starCalls = await page.evaluate(() => window.__starredCalls || []);
  assert.deepEqual(
    starCalls.map((c) => [c.threadId, c.starred]),
    [['t2', false], ['t2', true]],
    'toggling star in search modal calls set_thread_starred IPC',
  );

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
