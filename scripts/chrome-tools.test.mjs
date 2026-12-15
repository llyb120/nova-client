import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { AjvJsonSchemaValidator } from '@modelcontextprotocol/sdk/validation/ajv';

const tools = JSON.parse(await readFile(new URL('./browser-tools.json', import.meta.url), 'utf8'));
const byName = Object.fromEntries(tools.map(t => [t.name, t]));
const validator = new AjvJsonSchemaValidator();
const validates = (name, args) => validator.getValidator(byName[name].parameters)(args).valid;

test('six clean browser_* schemas cover navigation, view, pointer act, eval, debug, and site experience', () => {
  const cases = {
    browser_tabs: { action: 'open', url: 'https://example.com' },
    browser_view: { scope: 'viewport', screenshot: true, background: true, focusWindow: false },
    browser_act: {
      background: true,
      steps: [
        { op: 'click', id: 1 },
        { op: 'click', target: { role: 'option', name: 'APAC', exact: true } },
        { op: 'type', id: 2, text: 'hello', clear: true, submit: true },
        { op: 'hover', x: 100, y: 120 },
        { op: 'drag', x1: 10, y1: 10, x2: 200, y2: 200 },
        { op: 'drag', id: 4, toId: 5, mode: 'auto', durationMs: 220 },
        { op: 'drag', id: 4, toX: 320, toY: 180 },
        { op: 'scroll', dy: 500 },
        { op: 'press', key: 'Ctrl+C' },
        { op: 'dialog', accept: true, promptText: 'ok' },
        { op: 'upload', id: 3, files: ['report.pdf'] },
        { op: 'wait', ms: 100 },
      ],
    },
    browser_eval: { code: 'document.title', view: false },
    browser_debug: { kind: 'network', level: 'error' },
    browser_experience: { action: 'search', scope: 'https://example.com', task: '*' },
  };
  assert.deepEqual(Object.keys(byName).sort(), Object.keys(cases).sort());
  for (const [name, args] of Object.entries(cases)) {
    assert.equal(validates(name, args), true, name);
    assert.equal(validates(name, { ...args, extra: 1 }), false, `${name} rejects unknown fields`);
  }
});

test('browser_act and browser_view reject invalid arguments cleanly', () => {
  assert.equal(validates('browser_act', { steps: [] }), false);
  assert.equal(validates('browser_act', { steps: [{ op: 'invalid' }] }), false);
  assert.equal(validates('browser_act', { steps: [{ op: 'click', id: 0 }] }), false);
  assert.equal(validates('browser_view', { zoom: { x: 0, y: 0, width: 0, height: 10 } }), false);
  assert.equal(validates('browser_view', { zoom: { id: 5 } }), true);
  assert.equal(validates('browser_view', { snapshotId: 'snap-1', imageId: 'snap-1-0', zoom: { x: 10, y: 20, width: 100, height: 40 } }), true);
  assert.equal(validates('browser_act', { snapshotId: 'snap-1', imageId: 'snap-1-0', steps: [{ op: 'click', x: 50, y: 20 }] }), true);
  assert.equal(validates('browser_tabs', { action: 'list', query: 'github' }), true);
  assert.equal(validates('browser_tabs', { action: 'list', mode: 'auto' }), true);
  assert.equal(validates('browser_tabs', { action: 'open', url: 'https://example.com', mode: 'real', background: true }), true);
  assert.equal(validates('browser_tabs', { action: 'open', url: 'https://example.com', mode: 'headless' }), true);
  assert.equal(validates('browser_tabs', { action: 'open', url: 'https://example.com', mode: 'invalid' }), false);
  assert.equal(validates('browser_tabs', { action: 'switch', tab: 'C1', background: true }), true);
  assert.equal(validates('browser_debug', { kind: 'status' }), true);
  assert.equal(validates('browser_act', { steps: [{ op: 'dialog', accept: false }] }), true);
  assert.equal(validates('browser_act', { steps: [{ op: 'upload', files: ['a.txt'] }] }), true);
  assert.equal(validates('browser_act', { steps: [{ op: 'wait_until', selector: '#ready', networkIdle: true, timeoutMs: 15000 }], screenshot: 'auto' }), true);
  assert.equal(validates('browser_act', { steps: [{ op: 'expect', text: 'Success', goneText: 'Loading', urlContains: '/done' }] }), true);
  assert.equal(validates('browser_act', { steps: [{ op: 'collect_list', containerSelector: '.grid', itemSelector: '.row', maxItems: 300, maxScrolls: 30 }] }), true);
  assert.equal(validates('browser_act', { steps: [{ op: 'drag', fromId: 1, toId: 2, mode: 'html5' }] }), true);
  assert.equal(validates('browser_act', { steps: [{ op: 'drag', x: 20, y: 30, toId: 9 }] }), true);
  assert.equal(validates('browser_act', { steps: [{ op: 'type', target: { role: 'textbox', name: 'Email' }, text: 'a@b.c' }] }), true);
  assert.equal(validates('browser_act', { steps: [{ op: 'click', target: { role: 'button', extra: 1 } }] }), false);
  assert.equal(validates('browser_act', { steps: [{ op: 'scroll', dx: 400, dy: 0, axis: 'x' }] }), true);
  assert.equal(validates('browser_view', { screenshot: 'auto', diff: true }), true);
  assert.equal(validates('browser_view', { screenshot: 'invalid' }), false);
  assert.equal(validates('browser_eval', { code: 'document.title', frameId: 'F1' }), true);
  assert.equal(validates('browser_eval', { code: 'document.title', elementId: 7 }), true);
  for (const outcome of ['success', 'transient', 'precondition', 'invalid', 'failed']) {
    assert.equal(
      validates('browser_experience', { action: 'feedback', scope: 'https://a.com', task: 't', routeId: 'r1', outcome, reason: 'r' }),
      true,
      `feedback outcome ${outcome} must validate`,
    );
  }
  assert.equal(
    validates('browser_experience', {
      action: 'replay',
      scope: 'https://a.com',
      task: 'export',
      routeId: 'r1',
      params: { keyword: 'Q4' },
      allowConfirmed: false,
    }),
    true,
  );
});

test('bundled schemas use only runtime automation_schema supported keywords', () => {
  const keys = new Set([
    'type', 'properties', 'required', 'additionalProperties', 'description', 'enum',
    'minimum', 'maximum', 'exclusiveMinimum', 'minLength', 'maxLength', 'anyOf', 'minItems', 'maxItems', 'items',
  ]);
  const visit = s => {
    for (const key of Object.keys(s)) assert(keys.has(key), `unsupported schema key: ${key}`);
    if (s.type) assert(['object', 'string', 'boolean', 'integer', 'number', 'array'].includes(s.type), s.type);
    for (const child of Object.values(s.properties || {})) visit(child);
    for (const child of s.anyOf || []) visit(child);
    if (s.items) visit(s.items);
  };
  for (const tool of tools) visit(tool.parameters);
});
