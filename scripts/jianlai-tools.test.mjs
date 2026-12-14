import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { AjvJsonSchemaValidator } from '@modelcontextprotocol/sdk/validation/ajv';

const cuaTools = JSON.parse(await readFile(new URL('./cua-tools.json', import.meta.url), 'utf8'));
const expTools = JSON.parse(await readFile(new URL('./jianlai-tools.json', import.meta.url), 'utf8'));
const allTools = [...cuaTools, ...expTools];
const byName = Object.fromEntries(allTools.map((t) => [t.name, t]));
const validator = new AjvJsonSchemaValidator();
const valid = (name, args) => validator.getValidator(byName[name].parameters)(args).valid;

test('built-in desktop surface exposes five pure Cua tools plus jianlai_experience only', () => {
  const cases = {
    list_windows: { pid: 1234 },
    get_window_state: { pid: 1234, window_id: 5678, query: 'Save', include_screenshot: true },
    run_steps: {
      pid: 1234,
      window_id: 5678,
      observe: {},
      steps: [
        { tool: 'click', args: { element_token: 'e1' } },
        { tool: 'type_text', args: { text: 'hello' } },
      ],
    },
    run_script: {
      script: 'return list_windows();',
      timeout_ms: 5000,
    },
    cua_driver: {
      tool: 'zoom',
      args: { pid: 1234, window_id: 5678, rect: [0, 0, 200, 100] },
    },
    jianlai_experience: {
      action: 'save',
      recordingId: 'demo',
      scope: 'WeCom',
      task: 'Send message',
      conditions: ['Chat window open'],
      steps: ['Click send'],
      checks: ['Message visible'],
      evidence: 'Visible',
      redacted: true,
    },
  };
  assert.deepEqual(
    cuaTools.map((t) => t.name).sort(),
    ['cua_driver', 'get_window_state', 'list_windows', 'run_script', 'run_steps'],
  );
  assert.deepEqual(
    expTools.map((t) => t.name),
    ['jianlai_experience'],
  );
  assert.deepEqual(Object.keys(byName).sort(), Object.keys(cases).sort());
  for (const [name, args] of Object.entries(cases)) {
    assert.equal(valid(name, args), true, name);
    assert.equal(valid(name, { ...args, operation: 'act' }), false, `${name} rejects stray operation`);
  }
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
  assert.equal(valid('cua_driver', { tool: 'list' }), true);
  assert.equal(valid('cua_driver', { tool: 'describe', args: { name: 'click' } }), true);
  assert.equal(valid('cua_driver', { args: {} }), false);
  assert.equal(valid('run_steps', { steps: [] }), false);
  assert.equal(valid('run_script', { script: '' }), false);
  assert.equal(valid('get_window_state', { window_id: 1 }), false);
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
  for (const tool of allTools) visit(tool.parameters);
});
