// Offline design experiment, not part of Nova's runtime. No browser or desktop input.
// Run with node scripts/builtin-skills.prototype.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';

const names = {
  browser: ['browser_tabs', 'browser_view', 'browser_act', 'browser_eval', 'browser_debug', 'browser_experience'],
  cua: ['jianlai_list_windows', 'jianlai_get_window_state', 'jianlai_run_steps', 'jianlai_run_script', 'jianlai_driver'],
  jianlai: ['jianlai_recall', 'jianlai_experience'],
};
const index = new Map(Object.entries(names).flatMap(([pack, keys]) =>
  keys.map(key => [key, {pack, scope: pack === 'browser' ? 'chrome' : 'desktop'}])));
const entry = {
  name: 'builtin',
  description: '调用内置技能。网页可直接用 browser_tabs，args 传 {action:"list"} 或 {action:"open",url}。桌面直接用 jianlai_list_windows，args 可传 {app}。常用 browser_view、browser_act、jianlai_get_window_state、jianlai_run_steps。陌生工具传 describe=true，工具目录用 help。已知动作合批，后台优先。',
  parameters: {
    type: 'object', required: ['tool'], additionalProperties: false,
    properties: {
      tool: {type: 'string'}, args: {type: 'object'}, describe: {type: 'boolean'},
      _after: {type: 'array', items: {type: 'integer', minimum: 1}},
      _when: {type: 'object'}, _bind: {type: 'object', additionalProperties: {type: 'string'}},
    },
  },
};
const load = pack => JSON.parse(readFileSync(new URL(pack + '-tools.json', import.meta.url), 'utf8'));
const size = value => Buffer.byteLength(JSON.stringify(value));
const hash = value => createHash('sha256').update(JSON.stringify(value)).digest('hex');

// Mirror the text-only parts of provider.rs. These fixtures omit images, cache
// markers and provider options. Actual provider requests need Rust integration tests.
function wire({system, tools, messages}, protocol) {
  if (protocol === 'chat') return {
    header: {system, tools: tools.map(t => ({type:'function', function:{...t, strict:false}}))},
    history: messages,
  };
  if (protocol === 'responses') return {
    header: {instructions:system, tools: tools.map(t => ({type:'function', ...t, strict:false}))},
    history: messages.map(m => {
      if (m.role === 'tool') return {type:'function_call_output',call_id:m.tool_call_id,output:m.content};
      if (m.role === 'assistant') {
        const c = m.tool_calls[0];
        return {type:'function_call',call_id:c.id,...c.function};
      }
      return m;
    }),
  };
  assert.equal(protocol,'anthropic');
  return {
    header: {system:[{type:'text',text:system}], tools:tools.map(t => ({
      name:t.name, description:t.description, input_schema:t.parameters,
    }))},
    history: messages.map(m => {
      if (m.role === 'tool') return {role:'user',content:[{type:'tool_result',tool_use_id:m.tool_call_id,content:m.content}]};
      if (m.role === 'assistant') {
        const c = m.tool_calls[0];
        return {role:'assistant',content:[{type:'tool_use',id:c.id,name:c.function.name,input:JSON.parse(c.function.arguments)}]};
      }
      return m;
    }),
  };
}
function samePrefix(before, after) {
  for (const protocol of ['chat','responses','anthropic']) {
    const a = wire(before,protocol);
    const b = wire(after,protocol);
    assert.equal(hash(a.header),hash(b.header),protocol + ' header changed');
    assert.equal(JSON.stringify(a.history),JSON.stringify(b.history.slice(0,a.history.length)),protocol + ' history changed');
  }
}

// Only model an append-only log and the lookup boundary. The receipts below are fixtures.
function session(scopes) {
  const profiles = scopes.length ? [structuredClone(entry)] : [];
  const schemas = new Map();
  const seen = new Set();
  const messages = [{role:'user', content:'test'}];
  const system = 'fixed host rules';
  const snapshot = () => structuredClone({system, tools: profiles, messages});
  function call(req) {
    const key = req.tool;
    const can = name => scopes.includes(index.get(name)?.scope);
    if (!profiles.length || (key !== 'help' && !can(key))) throw Error('denied');
    const id = 'call-' + messages.length;
    let receipt;
    if (key === 'help') {
      receipt = {available: [...index.keys()].filter(can)};
    } else {
      const {pack, scope} = index.get(key);
      if (!schemas.has(pack)) schemas.set(pack, load(pack));
      const spec = schemas.get(pack).find(s => s.name === key);
      assert.ok(spec);
      if (req.describe) receipt = {schema: spec.parameters};
      else {
        for (const param of spec.parameters.required ?? []) assert.ok(Object.hasOwn(req.args ?? {}, param));
        receipt = {simulated: key};
        if (!seen.has(scope)) receipt.guide = scope + '@1';
        seen.add(scope);
      }
    }
    messages.push({role:'assistant', tool_calls:[{id, type:'function', function:{name:'builtin', arguments:JSON.stringify(req)}}]});
    messages.push({role:'tool', tool_call_id:id, content:JSON.stringify(receipt)});
    return receipt;
  }
  function compact() {
    messages.splice(0, messages.length, {role:'user',content:'summary without guides'});
    seen.clear();
  }
  return {snapshot, call, schemas, compact};
}
const s = session(['desktop','chrome']);
assert.equal(s.schemas.size, 0);
const fixed = ({system, tools}) => hash({system, tools});
function append(request) {
  const before = s.snapshot();
  const result = s.call(request);
  const after = s.snapshot();
  assert.equal(fixed(before), fixed(after));
  samePrefix(before, after);
  return result;
}
assert.equal(append({tool:'browser_tabs',args:{action:'list'}}).guide,'chrome@1');
assert.deepEqual([...s.schemas.keys()], ['browser']);
assert.ok(append({tool:'browser_act',describe:true}).schema.properties.steps);
assert.equal(append({tool:'jianlai_list_windows',args:{app:'Editor'}}).guide,'desktop@1');
assert.deepEqual([...s.schemas.keys()], ['browser','cua']);
assert.equal(append({tool:'browser_view',args:{}}).guide,undefined);
s.schemas.clear();
assert.equal(append({tool:'jianlai_get_window_state',args:{pid:123,window_id:456}}).guide,undefined);
const prior = s.snapshot();
s.compact();
assert.equal(fixed(prior), fixed(s.snapshot()));
assert.throws(() => samePrefix(prior,s.snapshot()), /history changed/);
assert.equal(append({tool:'browser_tabs',args:{action:'list'}}).guide,'chrome@1');
assert.equal(append({tool:'browser_tabs',args:{action:'list'}}).guide,undefined);
const chromeOnly = session(['chrome']);
assert.equal(chromeOnly.call({tool:'help'}).available.length, 6);
assert.throws(() => chromeOnly.call({tool:'jianlai_driver',args:{tool:'list'}}), /denied/);
assert.throws(() => chromeOnly.call({tool:'bash'}), /denied/);
assert.throws(() => session([]).call({tool:'browser_tabs'}), /denied/);
assert.equal(chromeOnly.schemas.size,0);
const eager = Object.keys(names).flatMap(pack => load(pack).filter(t => names[pack].includes(t.name)));
assert.equal(eager.length, index.size);
const base = s.snapshot();
assert.throws(() => samePrefix(base, {...base,tools:[entry, eager[0]]}), /header changed/);
assert.throws(() => samePrefix(base, {...base,system:base.system+' chrome loaded'}), /header changed/);
console.log('PASS: lazy lookup, direct first call, describe, handoff, cache eviction, scope checks, text prefix (3 protocols), compaction, negative controls');
console.log({currentTools:eager.length, currentBytes:size(eager), proposedBytes:size([entry]),
  reductionPercent: Number(((1-size([entry])/size(eager))*100).toFixed(1))});
