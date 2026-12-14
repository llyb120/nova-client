import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { AjvJsonSchemaValidator } from '@modelcontextprotocol/sdk/validation/ajv';

const tools = JSON.parse(await readFile(new URL('./jianlai-tools.json', import.meta.url), 'utf8'));
const byName = Object.fromEntries(tools.map((t) => [t.name, t]));
const validator = new AjvJsonSchemaValidator();
const valid = (name, args) => validator.getValidator(byName[name].parameters)(args).valid;

test('jianlai-tools.json defines jianlai_experience for knowledge graph and recipe replay', () => {
  assert.deepEqual(Object.keys(byName), ['jianlai_experience']);

  const saveArgs = {
    action: 'save',
    recordingId: 'demo',
    scope: 'Editor',
    task: 'Open',
    conditions: ['Home'],
    steps: ['Open'],
    checks: ['Visible'],
    evidence: 'Visible',
    redacted: true,
  };
  assert.equal(valid('jianlai_experience', saveArgs), true);
  assert.equal(valid('jianlai_experience', { ...saveArgs, operation: 'act' }), false, 'rejects stray operation');

  assert.equal(
    valid('jianlai_experience', {
      action: 'search',
      scope: 'Notepad',
      task: 'save file',
    }),
    true,
  );
  assert.equal(
    valid('jianlai_experience', {
      action: 'feedback',
      scope: 'Notepad',
      task: 'save file',
      routeId: 'exp-1',
      outcome: 'success',
      evidence: 'file saved',
      redacted: true,
    }),
    true,
  );
  assert.equal(
    valid('jianlai_experience', {
      action: 'replay',
      scope: 'Editor',
      task: 'Export',
      routeId: 'r1',
      params: { file: 'out.csv' },
      allowConfirmed: true,
    }),
    true,
  );
  assert.equal(valid('jianlai_experience', { action: 'invalid', scope: 'Editor', task: 'x' }), false);
  assert.equal(valid('jianlai_experience', { action: 'search' }), false);
  assert.equal(valid('jianlai_experience', { action: 'search', scope: 'Notepad', task: 'save', bogus: 1 }), false);
});

test('jianlai_tools.rs exposes native Cua Driver desktop tool surface without collisions', async () => {
  const rs = await readFile(new URL('../src-tauri/src/jianlai_tools.rs', import.meta.url), 'utf8');
  const expectedCuaTools = [
    'list_apps',
    'list_windows',
    'launch_app',
    'kill_app',
    'bring_to_front',
    'set_window_frame',
    'get_window_state',
    'get_desktop_state',
    'zoom',
    'verify_state',
    'get_screen_size',
    'get_cursor_position',
    'check_permissions',
    'run_steps',
    'run_script',
    'click',
    'double_click',
    'right_click',
    'type_text',
    'set_value',
    'press_key',
    'hotkey',
    'scroll',
    'drag',
    'move_cursor',
    'invoke_menu',
    'clipboard_read',
    'clipboard_write',
    'set_agent_cursor_enabled',
    'set_agent_cursor_motion',
    'set_agent_cursor_theme',
    'set_agent_cursor_badge',
    'get_agent_cursor_state',
    'get_guide',
  ];
  for (const name of expectedCuaTools) {
    assert(rs.includes(`"${name}"`), `jianlai_tools.rs must expose Cua tool ${name}`);
  }
  const browserTools = JSON.parse(await readFile(new URL('./browser-tools.json', import.meta.url), 'utf8'));
  const browserNames = new Set(browserTools.map((t) => t.name));
  for (const name of expectedCuaTools) {
    assert(!browserNames.has(name), `Cua tool ${name} must not collide with browser_*`);
  }
});

test('schemas stay within the shared runtime validator vocabulary', () => {
  const keys = new Set([
    'type', 'properties', 'required', 'additionalProperties', 'description',
    'enum', 'minimum', 'maximum', 'exclusiveMinimum', 'minLength', 'maxLength',
    'anyOf', 'minItems', 'maxItems', 'items',
  ]);
  const visit = (s) => {
    for (const key of Object.keys(s)) assert(keys.has(key), key);
    for (const v of Object.values(s.properties || {})) visit(v);
    for (const v of s.anyOf || []) visit(v);
    if (s.items) visit(s.items);
  };
  for (const tool of tools) visit(tool.parameters);
});
