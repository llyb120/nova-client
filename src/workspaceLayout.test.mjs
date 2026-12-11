import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';

// Run with: node src/workspaceLayout.test.mjs
const { outputFiles } = await build({
  entryPoints: [fileURLToPath(new URL('./workspaceLayout.ts', import.meta.url))],
  bundle: true, platform: 'node', format: 'esm', write: false,
});
const moduleUrl = `data:text/javascript;base64,${Buffer.from(outputFiles[0].contents).toString('base64')}`;
const storage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
try {
  for (const mode of ['browser', 'files', 'artifacts', 'git']) {
    const saved = { open: true, widthRatio: .5, minimap: false, softWrap: false, mode };
    const values = new Map([['fd:workspaceLayout', JSON.stringify(saved)]]);
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: {
      getItem: key => values.get(key) ?? null,
      setItem: (key, value) => values.set(key, value),
    } });
    const { workspaceLayout, setWorkspaceLayout, syncWorkspaceOpen, openWorkspaceBrowser, clearPendingWorkspaceBrowsers } = await import(`${moduleUrl}#${mode}`);
    // 保存过的 open 不再跨会话/重启恢复：侧栏开合按会话记。
    assert.deepEqual({ ...workspaceLayout }, { ...saved, open: false });
    setWorkspaceLayout({ open: true });
    assert.deepEqual(JSON.parse(values.get('fd:workspaceLayout')), { ...saved, open: false });
    // 一个会话打开不带着别的会话一起开；切回来仍记得。
    syncWorkspaceOpen('a');
    setWorkspaceLayout({ open: true });
    syncWorkspaceOpen('b');
    assert.equal(workspaceLayout.open, false);
    syncWorkspaceOpen('a');
    assert.equal(workspaceLayout.open, true);
    // 首页没有侧栏：只保存当前会话的开合，不改它。
    syncWorkspaceOpen(null);
    assert.equal(workspaceLayout.open, true);
    syncWorkspaceOpen('a');
    assert.equal(workspaceLayout.open, true);
    // 后台会话打开网页不抢画面；切回来时打开浏览器，之后允许手动关闭。
    setWorkspaceLayout({ open: false, mode: 'files' });
    openWorkspaceBrowser('b', 'a');
    assert.equal(workspaceLayout.open, false);
    assert.equal(workspaceLayout.mode, 'files');
    syncWorkspaceOpen('b');
    assert.equal(workspaceLayout.open, true);
    assert.equal(workspaceLayout.mode, 'browser');
    setWorkspaceLayout({ open: false });
    syncWorkspaceOpen('a');
    syncWorkspaceOpen('b');
    assert.equal(workspaceLayout.open, false);
    openWorkspaceBrowser('b', 'b');
    assert.equal(workspaceLayout.open, true);
    // 关闭无头模式后，不再兑现后台尚未显示的打开请求。
    setWorkspaceLayout({ open: false });
    syncWorkspaceOpen('a');
    setWorkspaceLayout({ mode: 'files' });
    openWorkspaceBrowser('b', 'a');
    clearPendingWorkspaceBrowsers();
    syncWorkspaceOpen('b');
    assert.equal(workspaceLayout.open, false);
    assert.equal(workspaceLayout.mode, 'files');
    // 会话刚切换但布局 effect 尚未执行时，前台通知也不能被旧状态覆盖。
    openWorkspaceBrowser('a', 'a');
    syncWorkspaceOpen('a');
    assert.equal(workspaceLayout.open, true);
    assert.equal(workspaceLayout.mode, 'browser');
  }
  // 未知模式、已移除的 terminal 模式与越界宽度回落到默认值。
  for (const bogusMode of ['bogus', 'terminal']) {
    const values = new Map([['fd:workspaceLayout', JSON.stringify({ open: true, widthRatio: 2, minimap: false, softWrap: false, mode: bogusMode })]]);
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: {
      getItem: key => values.get(key) ?? null,
      setItem: (key, value) => values.set(key, value),
    } });
    const { workspaceLayout } = await import(`${moduleUrl}#invalid-${bogusMode}`);
    assert.deepEqual({ ...workspaceLayout }, { open: false, widthRatio: null, minimap: false, softWrap: false, mode: 'files' });
  }
} finally {
  if (storage) Object.defineProperty(globalThis, 'localStorage', storage);
  else delete globalThis.localStorage;
}
console.log('Workspace modes, session-scoped open state and unknown-mode fallback passed.');

// 全局偏好同步：改 open 不触发后端，改宽度/缩略图/软换行/模式才触发；
// 从后端应用偏好时不回调（否则 A→B→A 回环）。
{
  const values = new Map();
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: {
    getItem: key => values.get(key) ?? null,
    setItem: (key, value) => values.set(key, value),
  } });
  const {
    workspaceLayout, setWorkspaceLayout, registerWorkspaceLayoutPersist,
    applyWorkspaceLayoutFromBackend, getWorkspaceLayoutPrefs,
  } = await import(`${moduleUrl}#sync`);
  const persisted = [];
  registerWorkspaceLayoutPersist(prefs => persisted.push(prefs));

  setWorkspaceLayout({ open: true });
  assert.deepEqual(persisted, [], '开合是会话内的，不该同步到后端');

  setWorkspaceLayout({ widthRatio: .35, minimap: false, softWrap: false, mode: 'git' });
  assert.deepEqual(persisted, [{ widthRatio: .35, minimap: false, softWrap: false, mode: 'git' }]);
  assert.deepEqual(getWorkspaceLayoutPrefs(), { widthRatio: .35, minimap: false, softWrap: false, mode: 'git' });

  // 应用后端偏好：更新全局字段、保留本窗口 open、不再回调后端。
  const before = persisted.length;
  applyWorkspaceLayoutFromBackend({ widthRatio: .5, minimap: true, softWrap: true, mode: 'artifacts' });
  assert.equal(persisted.length, before, '应用后端偏好不能反向调用 persist');
  assert.equal(workspaceLayout.open, true, '本窗口开合状态不能被后端覆盖');
  assert.deepEqual(getWorkspaceLayoutPrefs(), { widthRatio: .5, minimap: true, softWrap: true, mode: 'artifacts' });
  assert.deepEqual(JSON.parse(values.get('fd:workspaceLayout')), { open: false, widthRatio: .5, minimap: true, softWrap: true, mode: 'artifacts' });

  // 后端脏值同样被规范化。
  applyWorkspaceLayoutFromBackend({ widthRatio: 5, mode: 'nope' });
  assert.deepEqual(getWorkspaceLayoutPrefs(), { widthRatio: null, minimap: true, softWrap: true, mode: 'files' });

  registerWorkspaceLayoutPersist(null);
  setWorkspaceLayout({ minimap: false });
  assert.equal(persisted.length, before, '注销后不再回调');
}
console.log('Workspace layout backend sync (no echo, open preserved) passed.');
