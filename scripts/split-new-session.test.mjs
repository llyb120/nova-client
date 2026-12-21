// Real Solid 2 + Playwright verification: creating a new session from a split pane
// always attaches to that initiating split pane (expanded CLI sibling, in-flight focus switch,
// collapsed group, group context menu, terminal/worktree creation, and failure rollback).
import assert from 'node:assert/strict';
import { writeFile, rm } from 'node:fs/promises';
import { createServer } from 'vite';
import { chromium } from 'playwright-core';

const name = `split-new-session-check-${process.pid}`;
let server, browser;
try {
  await writeFile(`${name}.html`, `<div id="root"></div><script type="module" src="/${name}.tsx"></script>`);
  await writeFile(`${name}.tsx`, `
    import { render } from '@solidjs/web';
    import App from './src/App';
    import {
      setState,
      state,
      paneThreads,
      createThreadOptimistic,
      createTerminalThread,
      createThread,
    } from './src/store';
    import {
      paneColumns,
      focusedColumnId,
      splitColumn,
      activateTab,
      toggleTabGroupCollapsed,
      isTabGroupCollapsed,
    } from './src/sessionTabsStore';
    import './src/app.css';

    window.__setState = setState;
    window.__state = state;
    window.__paneThreads = paneThreads;
    window.__paneColumns = () => paneColumns();
    window.__focusedColumnId = () => focusedColumnId();
    window.__splitColumn = splitColumn;
    window.__activateTab = activateTab;
    window.__toggleTabGroupCollapsed = toggleTabGroupCollapsed;
    window.__isTabGroupCollapsed = isTabGroupCollapsed;
    window.__createThreadOptimistic = createThreadOptimistic;
    window.__createTerminalThread = createTerminalThread;
    window.__createThread = createThread;

    render(() => <App />, document.getElementById('root'));
  `);

  server = await createServer({
    logLevel: 'silent',
    optimizeDeps: { entries: [`${name}.html`] },
    server: { host: '127.0.0.1', port: 5197, strictPort: false },
  });
  await server.listen();
  browser = await chromium.launch({ channel: 'msedge', headless: true });
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
  const page = await context.newPage();
  page.setDefaultTimeout(10000);

  await page.addInitScript(() => {
    localStorage.clear();
    localStorage.setItem('nova:cli-pip-thread-states', JSON.stringify({
      t1: { mode: 'expanded', restoreMode: 'expanded' },
    }));
    let seq = 10;
    window.__failNextCreate = false;
    const threads = [
      {
        id: 't1',
        title: 'CLI Alpha',
        cwd: 'D:/proj/alpha',
        agentKind: 'lyra',
        model: null,
        createdAt: 1000,
        updatedAt: 2000,
        running: false,
        starred: false,
        unreadTurns: 0,
        terminalThread: true,
        terminalConfig: { mode: 'antigravity', model: 'gemini', initCommand: '', shell: '', args: [] },
      },
      {
        id: 't2',
        title: 'Chat Beta',
        cwd: 'D:/proj/beta',
        agentKind: 'lyra',
        model: 'gpt-5',
        createdAt: 1100,
        updatedAt: 2100,
        running: false,
        starred: false,
        unreadTurns: 0,
      },
    ];
    const threadsById = Object.fromEntries(threads.map((t) => [t.id, { ...t, items: [] }]));
    const listeners = new Map();
    const eventListeners = new Map();
    let cbSeq = 1;
    window.__terminalCreates = [];
    window.__terminalPromptWrites = [];
    window.__addExistingThread = (meta) => {
      threads.push({ ...meta });
      threadsById[meta.id] = { ...meta, items: [] };
    };
    window.__emitTauri = (event, payload) => {
      for (const handlerId of eventListeners.get(event) ?? []) {
        listeners.get(handlerId)?.({ event, payload });
      }
    };
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
      unregisterListener(event, id) {
        eventListeners.get(event)?.delete(id);
      },
    };
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main' } },
      transformCallback: (fn) => { const id = cbSeq++; listeners.set(id, fn); return id; },
      unregisterCallback: (id) => { listeners.delete(id); },
      invoke: async (cmd, args) => {
        if (cmd === 'plugin:app|version') return '0.1.820';
        if (cmd === 'get_settings') return {
          theme: 'ink-dark',
          autoMode: false,
          simpleMode: false,
          defaultMode: 'build',
          lyraEnabled: true,
          modelFavorites: [],
          sessionShortcuts: [],
          sceneModels: {
            lightweight: [{ agentKind: 'lyra', model: 'gpt-5' }],
            coding: [{ agentKind: 'lyra', model: 'gpt-5' }],
            computer: [{ agentKind: 'lyra', model: 'gpt-5' }],
          },
          terminalMenuItems: [
            { id: 'agy-1', name: 'Antigravity', mode: 'antigravity', model: 'gemini', command: '', shell: '', args: [] },
          ],
          relayEnabled: false,
        };
        if (cmd === 'list_threads') return threads.map((t) => ({ ...t }));
        if (cmd === 'list_projects') return [{ path: 'D:/proj/alpha' }, { path: 'D:/proj/beta' }];
        if (cmd === 'get_model_options') return {
          agentKind: 'lyra',
          pending: false,
          configOptions: [{ id: 'model', currentValue: 'gpt-5', options: [{ value: 'gpt-5', name: 'GPT-5' }] }],
        };
        if (cmd === 'list_slash_commands') return [];
        if (cmd === 'get_relay_status') return { enabled: false, connected: false };
        if (cmd === 'list_peers') return [];
        if (cmd === 'list_roaming_folders') return [];
        if (cmd === 'get_relay_inbox') return [];
        if (cmd === 'list_schedules') return [];
        if (cmd === 'get_delegate_snapshot') return { configs: {} };
        if (cmd === 'list_prompt_history') return [];
        if (cmd === 'save_prompt_history') return null;
        if (cmd === 'get_agy_terminal_turns' || cmd === 'list_agy_terminal_turns') return [];
        if (cmd === 'get_agy_swarm_state') return null;
        if (cmd === 'list_antigravity_accounts') return { accounts: [] };
        if (cmd === 'personal_bot_store') return args?.op?.kind === 'index' || args?.op?.kind === 'page' ? [] : null;
        if (cmd === 'start_workspace_terminal') return { sessionId: 'pty-1', shell: 'pwsh', replay: '', phase: 'idle', exitCode: null };
        if (cmd === 'resize_workspace_terminal' || cmd === 'write_workspace_terminal') return null;
        if (cmd === 'terminal_create') {
          const meta = threadsById[args.threadId];
          const mode = meta?.terminalConfig?.mode;
          const cliKind = mode === 'antigravity' || mode === 'devin' || mode === 'codex' ? mode : undefined;
          window.__terminalCreates.push({ id: args.id, threadId: args.threadId, cols: args.cols, rows: args.rows, cliKind });
          return {
            sessionId: args.id,
            viewerId: 1,
            primary: true,
            reused: false,
            altScreen: cliKind === 'antigravity' || cliKind === 'codex',
            cliKind,
            cols: args.cols,
            rows: args.rows,
          };
        }
        if (cmd === 'terminal_write_prompt') {
          window.__terminalPromptWrites.push({ id: args.id, text: args.text, submit: args.submit });
          return null;
        }
        if (cmd === 'terminal_write' || cmd === 'terminal_resize' || cmd === 'terminal_ack' || cmd === 'terminal_close') return null;
        if (cmd === 'directory_exists') return true;
        if (cmd === 'is_git_repo') return false;
        if (cmd === 'scratch_dir') return 'D:/proj/__scratch__/s1';
        if (cmd === 'get_thread_view' || cmd === 'get_thread') {
          return threadsById[args.threadId] || { id: args.threadId, title: args.threadId, cwd: 'D:/proj/alpha', agentKind: 'lyra', createdAt: 1, updatedAt: 1, items: [] };
        }
        if (cmd === 'create_thread') {
          await new Promise((r) => setTimeout(r, 120));
          if (window.__failNextCreate) {
            window.__failNextCreate = false;
            throw new Error('simulated create failure');
          }
          const id = `t-new-${++seq}`;
          const t = {
            id,
            title: `New ${id}`,
            cwd: args.cwd || 'D:/proj/beta',
            agentKind: args.agentKind || 'lyra',
            model: args.model || 'gpt-5',
            mode: 'build',
            createdAt: Date.now(),
            updatedAt: Date.now(),
            running: false,
            starred: false,
            unreadTurns: 0,
            items: [],
          };
          threads.unshift({ ...t });
          threadsById[id] = t;
          return t;
        }
        if (cmd === 'create_terminal_thread') {
          await new Promise((r) => setTimeout(r, 100));
          const id = `t-term-${++seq}`;
          const t = {
            id,
            title: args.title || `Term ${id}`,
            cwd: args.cwd || 'D:/proj/beta',
            agentKind: 'lyra',
            model: null,
            createdAt: Date.now(),
            updatedAt: Date.now(),
            running: false,
            starred: false,
            unreadTurns: 0,
            terminalThread: true,
            terminalConfig: args.terminalConfig || null,
            items: [],
          };
          threads.unshift({ ...t });
          threadsById[id] = t;
          return t;
        }
        if (cmd === 'send_prompt') {
          await new Promise((r) => setTimeout(r, 60));
          return null;
        }
        if (cmd === 'set_thread_mode') return null;
        if (cmd === 'report_activity') return null;
        if (cmd === 'plugin:event|listen') {
          let set = eventListeners.get(args.event);
          if (!set) { set = new Set(); eventListeners.set(args.event, set); }
          set.add(args.handler);
          return args.handler;
        }
        if (cmd === 'plugin:window|is_maximized') return false;
        return null;
      },
    };
  });

  await page.goto(`${server.resolvedUrls.local[0]}${name}.html`, { waitUntil: 'domcontentloaded', timeout: 60000 });
  await page.waitForFunction(() => window.__state.threads.length === 2);

  // Build 2 split columns: col-1 has expanded CLI (t1 / alpha), col-2 has Chat (t2 / beta); focus col-1.
  await page.evaluate(async () => {
    await window.__activateTab('t1');
    await window.__activateTab('t2');
    await window.__splitColumn({ anchorColumnId: 'col-1', side: 'right', moveTabId: 't2' });
    await window.__activateTab('t1');
  });
  await page.waitForTimeout(250);

  // 1. Click + on col-2 while col-1 (expanded CLI) is focused:
  //    HomeView must inherit col-2 (beta + Chat), NOT col-1 (alpha + Antigravity CLI),
  //    and submitting must keep focus on col-2 & attach the new session to col-2 (col-1 must NOT steal focus).
  await page.locator('.pane-column[data-column-id="col-2"] .session-tabs-new').click();
  await page.locator('.home-composer textarea').waitFor();
  const inherited = await page.evaluate(() => ({
    focused: window.__focusedColumnId(),
    composerText: document.querySelector('.home-composer')?.textContent ?? '',
    placeholder: document.querySelector('.home-composer textarea')?.getAttribute('placeholder') ?? '',
  }));
  assert.equal(inherited.focused, 'col-2');
  assert.ok(inherited.composerText.includes('beta'), `expected col-2 project beta, got: ${inherited.composerText}`);
  assert.ok(!inherited.placeholder.includes('Antigravity'), `must not inherit col-1 CLI preset, got: ${inherited.placeholder}`);

  await page.locator('.home-composer textarea').fill('hello from col-2');
  await page.locator('.home-composer .composer-btn.send').click();
  await page.waitForFunction(() => {
    const col2 = window.__paneColumns().find((c) => c.id === 'col-2');
    return col2?.tabIds.includes('t-new-11');
  });
  await page.waitForTimeout(200);
  const after1 = await page.evaluate(() => ({
    focused: window.__focusedColumnId(),
    currentId: window.__state.currentId,
    cols: window.__paneColumns(),
  }));
  assert.equal(after1.focused, 'col-2', 'expanded CLI in col-1 must not steal focus from col-2');
  assert.equal(after1.currentId, 't-new-11');
  assert.deepEqual(after1.cols.find((c) => c.id === 'col-2').tabIds, ['t2', 't-new-11']);
  assert.equal(after1.cols.find((c) => c.id === 'col-2').activeTabId, 't-new-11');

  // 2. Click + on col-2, submit optimistic chat, and immediately click col-1 while create_thread is in-flight:
  //    t-new-12 must still attach to col-2 without stealing focus back from col-1.
  await page.locator('.pane-column[data-column-id="col-2"] .session-tabs-new').click();
  await page.locator('.home-composer textarea').waitFor();
  await page.locator('.home-composer textarea').fill('in-flight background pane');
  await page.locator('.home-composer .composer-btn.send').click();
  await page.waitForTimeout(25);
  await page.locator('.pane-column[data-column-id="col-1"] .pane-body').click({ position: { x: 40, y: 40 } });
  await page.waitForFunction(() => {
    const col2 = window.__paneColumns().find((c) => c.id === 'col-2');
    return col2?.tabIds.includes('t-new-12');
  });
  await page.waitForTimeout(150);
  const after2 = await page.evaluate(() => ({
    focused: window.__focusedColumnId(),
    currentId: window.__state.currentId,
    cols: window.__paneColumns(),
    hasBgPane: Boolean(window.__paneThreads['t-new-12']),
  }));
  assert.equal(after2.focused, 'col-1', 'user focus on col-1 must be preserved');
  assert.equal(after2.currentId, 't1');
  assert.deepEqual(after2.cols.find((c) => c.id === 'col-2').tabIds, ['t2', 't-new-11', 't-new-12']);
  assert.equal(after2.cols.find((c) => c.id === 'col-2').activeTabId, 't-new-12');
  assert.equal(after2.cols.find((c) => c.id === 'col-2').activeThreadId, 't-new-12');
  assert.equal(after2.hasBgPane, true, 'background pane view should be hydrated for col-2');

  // 3. Collapsed project group in col-2 auto-expands when a new session attaches to col-2.
  await page.evaluate(() => window.__toggleTabGroupCollapsed('D:/proj/beta'));
  assert.equal(await page.evaluate(() => window.__isTabGroupCollapsed('D:/proj/beta')), true);
  await page.locator('.pane-column[data-column-id="col-2"] .session-tabs-new').click();
  await page.locator('.home-composer textarea').waitFor();
  await page.locator('.home-composer textarea').fill('expand group test');
  await page.locator('.home-composer .composer-btn.send').click();
  await page.waitForFunction(() => {
    const col2 = window.__paneColumns().find((c) => c.id === 'col-2');
    return col2?.tabIds.includes('t-new-13');
  });
  assert.equal(await page.evaluate(() => window.__isTabGroupCollapsed('D:/proj/beta')), false, 'collapsed group should expand so new tab is visible');
  assert.equal(await page.locator('.pane-column[data-column-id="col-2"] .session-tab[data-tab-id="t-new-13"]').count(), 1);

  // 4. Right-click col-2's project group in HomeView (allColumns=true while col-1 focused) -> "在此项目新建终端":
  //    Must attach to col-2 (group owner), NOT col-1.
  await page.evaluate(async () => { await window.__activateTab('t1'); });
  await page.locator('.pane-column[data-column-id="col-1"] .session-tabs-new').click();
  await page.locator('.home-composer textarea').waitFor();
  await page.locator('.chrome-tab-group[data-group-key="D:/proj/beta"] .chrome-tab-group-pill').click({ button: 'right' });
  await page.locator('.group-ctx-menu').waitFor();
  await page.locator('.group-ctx-menu button.ctx-item', { hasText: '在此项目新建终端' }).click();
  await page.waitForFunction(() => {
    const col2 = window.__paneColumns().find((c) => c.id === 'col-2');
    return col2?.tabIds.includes('t-term-14');
  });
  const after4 = await page.evaluate(() => ({
    focused: window.__focusedColumnId(),
    currentId: window.__state.currentId,
    cols: window.__paneColumns(),
  }));
  assert.equal(after4.focused, 'col-2');
  assert.equal(after4.currentId, 't-term-14');
  assert.equal(after4.cols.find((c) => c.id === 'col-1').tabIds.includes('t-term-14'), false);
  assert.equal(after4.cols.find((c) => c.id === 'col-2').activeTabId, 't-term-14');

  // 5. Failed optimistic creation in col-2 after switching focus to col-1 rolls back cleanly.
  await page.locator('.pane-column[data-column-id="col-2"] .session-tabs-new').click();
  await page.locator('.home-composer textarea').waitFor();
  await page.evaluate(() => { window.__failNextCreate = true; });
  await page.locator('.home-composer textarea').fill('will fail');
  await page.locator('.home-composer .composer-btn.send').click();
  await page.waitForTimeout(25);
  await page.locator('.pane-column[data-column-id="col-1"] .pane-body').click({ position: { x: 40, y: 40 } });
  await page.waitForTimeout(260);
  const after5 = await page.evaluate(() => ({
    focused: window.__focusedColumnId(),
    currentId: window.__state.currentId,
    col2: window.__paneColumns().find((c) => c.id === 'col-2'),
  }));
  assert.equal(after5.focused, 'col-1');
  assert.equal(after5.currentId, 't1');
  assert.equal(after5.col2.activeThreadId?.startsWith('__pending__'), false, 'failed pending id must be rolled back');
  assert.ok(after5.col2.activeTabId, 'col-2 must restore a valid fallback tab');

  // 6. Creating a new CLI session with a prompt and switching to another tab BEFORE create_terminal_thread
  //    resolves must still start its PTY and auto-send its initial prompt once idle arrives in the background.
  const createsBefore6 = await page.evaluate(() => window.__terminalCreates.length);
  const promptWritesBefore6 = await page.evaluate(() => window.__terminalPromptWrites.length);
  await page.evaluate(() => {
    const preset = {
      id: 'agy-1',
      name: 'Antigravity',
      mode: 'antigravity',
      model: 'gemini',
      command: '',
      shell: '',
      args: [],
    };
    window.__bgCliPromise = window.__createTerminalThread(
      'D:/proj/beta',
      preset,
      { text: '后台新建并立刻切走标签后自动发送', images: [] },
      null,
      'col-2',
    );
  });
  // Immediately switch focus away to col-1 while create_terminal_thread (100ms delay) is still in flight.
  await page.waitForTimeout(20);
  await page.evaluate(async () => { await window.__activateTab('t1'); });
  const bgCliId = await page.evaluate(() => window.__bgCliPromise);
  await page.waitForFunction((n) => window.__terminalCreates.length > n, createsBefore6);
  const bgCreate = await page.evaluate(
    (tid) => window.__terminalCreates.find((c) => c.threadId === tid),
    bgCliId,
  );
  assert.ok(bgCreate, 'background-created CLI tab must invoke terminal_create even when switched away before creation completes');
  assert.equal(bgCreate.cliKind, 'antigravity');

  // Keep col-1 focused while the background CLI finishes initializing -> idle signal must trigger background auto-send.
  await page.evaluate(({ tid, sid }) => {
    window.__emitTauri('terminal:agy-state', { threadId: tid, sessionId: sid, state: 'idle' });
  }, { tid: bgCliId, sid: bgCreate.id });
  await page.waitForFunction(
    ({ since, sid }) => window.__terminalPromptWrites.slice(since).some((w) => w.id === sid),
    { since: promptWritesBefore6, sid: bgCreate.id },
  );
  const bgWrite = await page.evaluate(
    ({ since, sid }) => window.__terminalPromptWrites.slice(since).find((w) => w.id === sid),
    { since: promptWritesBefore6, sid: bgCreate.id },
  );
  assert.equal(bgWrite.text, '后台新建并立刻切走标签后自动发送');
  assert.equal(bgWrite.submit, 'enter');

  // 7. Clicking an existing uninitialized CLI tab and immediately switching away before
  //    openThread / TerminalSessionView mounts must still prestart its PTY once and keep it alive.
  const createsBefore7 = await page.evaluate(() => window.__terminalCreates.length);
  await page.evaluate(() => {
    const existingCli = {
      id: 't-existing-uninit-cli',
      title: 'Uninitialized Existing CLI',
      cwd: 'D:/proj/beta',
      agentKind: 'lyra',
      model: null,
      createdAt: 1200,
      updatedAt: 2200,
      running: false,
      starred: false,
      unreadTurns: 0,
      terminalThread: true,
      terminalConfig: { mode: 'antigravity', model: 'gemini', initCommand: '', shell: '', args: [] },
    };
    window.__addExistingThread(existingCli);
    window.__setState((s) => { s.threads.push(existingCli); });
  });
  // Wait for Solid 2 store flush so the existing CLI thread is present before user clicks it.
  await page.waitForFunction(() => window.__state.threads.some((t) => t.id === 't-existing-uninit-cli'));
  await page.evaluate(() => {
    // Fire activateTab for the uninitialized CLI and immediately switch away to t2 without waiting.
    void window.__activateTab('t-existing-uninit-cli');
    void window.__activateTab('t2');
  });
  await page.waitForFunction(
    (n) => window.__terminalCreates.slice(n).some((c) => c.threadId === 't-existing-uninit-cli'),
    createsBefore7,
  );
  // Switch back to the CLI tab later and ensure it reuses the already-started PTY (no duplicate terminal_create).
  await page.evaluate(async () => { await window.__activateTab('t-existing-uninit-cli'); });
  await page.waitForTimeout(200);
  const existingCliCreates = await page.evaluate(
    () => window.__terminalCreates.filter((c) => c.threadId === 't-existing-uninit-cli'),
  );
  assert.equal(existingCliCreates.length, 1, 'prestarted existing CLI tab must start once and be reused when switched back');
  assert.equal(existingCliCreates[0].cliKind, 'antigravity');

  console.log('split-new-session verification passed.');
} finally {
  if (browser) await browser.close();
  if (server) await server.close();
  await rm(`${name}.html`, { force: true });
  await rm(`${name}.tsx`, { force: true });
}
