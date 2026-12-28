// Real JSONL MCP stdio peer for mcp/tests.rs; no SDK or npm install required.
import fs from 'node:fs';
import readline from 'node:readline';
import { spawn } from 'node:child_process';
const [mode, trace] = process.argv.slice(2);
const record = value => fs.appendFileSync(trace, JSON.stringify(value) + '\n');
const send = value => {
  let wire = JSON.stringify(value);
  if (mode === 'schema_mixed_numeric') {
    // Keep the lexical decimal/large integer distinct on actual MCP wire.
    // JS JSON.stringify would otherwise round/erase the .0 and defeat this test.
    const numbers = {'__FLOAT_POS__':'9007199254740992.0','__FLOAT_NEG__':'-9007199254740992.0',
      '__INTEGER_POS__':'9007199254740993','__INTEGER_NEG__':'-9007199254740993'};
    for (const [placeholder,exact] of Object.entries(numbers)) wire=wire.replaceAll(JSON.stringify(placeholder),exact);
  }
  process.stdout.write(wire + '\n');
};
const result = (id, value) => send({ jsonrpc: '2.0', id, result: value });
record({ event: 'start', pid: process.pid });
if (mode === 'descendant') {
  const child = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'ignore' });
  record({ event: 'descendant', pid: child.pid });
}
let initialized = false;
let lists = 0;
let handshake;
let replies = 0;
const initResult = { protocolVersion: '2025-06-18', capabilities: { tools: { listChanged: true } }, serverInfo: { name: 'mock', version: '1' } };
const lookup = () => {
  let schema={type:'object', properties:{query:{type:mode==='shape_changed'&&lists>1?'integer':'string',description:mode==='changed'&&lists>1?'NEW_SCHEMA':'LOOKUP_SCHEMA_ONLY'},...(mode==='bounded_args'?{top_k:{type:'integer',minimum:1,maximum:5},label:{type:'string',maxLength:4}}:{})}};
  const unsupported={
    schema_pattern:{type:'object',properties:{query:{type:'string',pattern:'^safe$'}}},
    schema_oneof:{type:'object',oneOf:[{required:['a']},{required:['b']}]},
    schema_allof:{type:'object',allOf:[{required:['a']}]},
    schema_anyof:{type:'object',anyOf:[{required:['a']}]},
    schema_not:{type:'object',not:{required:['query']}},
    schema_bool:{type:'object',properties:{query:false}},
    schema_ref:{type:'object',properties:{query:{$ref:'https://example.invalid/never-fetch'}}},
    schema_patterns:{type:'object',patternProperties:{'^x':{type:'string'}},additionalProperties:false},
    schema_tuple:{type:'object',properties:{query:{type:'array',items:[{type:'number'}]}}},
    schema_unknown_type:{type:'object',properties:{query:{type:'made-up-constraint'}}},
    schema_extra_denied:{type:'object',additionalProperties:false},
    schema_extra_typed:{type:'object',additionalProperties:{type:'string'}},
    schema_annotations:{type:'object',title:'Annotation fixture',description:'No extra validation',default:{pattern:'not schema syntax'},examples:[{oneOf:'annotation data'}],properties:{query:{type:'string',title:'Query',deprecated:false,readOnly:true,writeOnly:false,$comment:'annotation',default:'ok'}}},
  };
  if(unsupported[mode])schema=unsupported[mode];
  if(mode==='schema_mixed_numeric')schema={type:'object',properties:{
    upper:{type:'integer',maximum:'__FLOAT_POS__'},lower:{type:'integer',minimum:'__FLOAT_NEG__'},
    exclusive:{type:'integer',exclusiveMaximum:'__FLOAT_POS__'},
    minimumInt:{type:'number',minimum:'__INTEGER_POS__'},maximumInt:{type:'number',maximum:'__INTEGER_NEG__'},
    fractionMax:{type:'integer',maximum:1.5},fractionMin:{type:'integer',minimum:-1.5},
    nested:{type:'object',additionalProperties:{type:'array',items:{type:'integer',maximum:'__FLOAT_POS__'}}}
  }};
  return {name:'lookup',description:mode==='secret'?'test '+process.env.MCP_TEST_SECRET:'Look up a value',inputSchema:schema};
};
readline.createInterface({ input: process.stdin }).on('line', line => {
  const m = JSON.parse(line);
  if (!m.method) {
    const valid = m.id === 'unsupported'
      ? m.error?.code === -32601 && !('result' in m)
      : m.id === 999 && m.result && !('error' in m);
    record({ event: 'client_reply', valid });
    if (!valid) process.exit(7);
    if (++replies === 2) result(handshake, initResult);
    return;
  }
  record({ method: m.method, cursor: m.params?.cursor, name: m.params?.name, ...(['shape_changed','bounded_args','notification'].includes(mode)&&m.method==='tools/call'?{arguments:m.params.arguments}:{}) });
  if (m.method === 'initialize') {
    if (mode === 'init_hang') return;
    if (mode === 'bad_version') { result(m.id, { ...initResult, protocolVersion: '2099-01-01' }); return; }
    if (mode === 'batch_version') { result(m.id, { ...initResult, protocolVersion: '2025-03-26' }); return; }
    if (mode === 'client_request') {
      handshake = m.id;
      send({ jsonrpc: '2.0', id: 'unsupported', method: 'sampling/createMessage', params: {} });
      send({ jsonrpc: '2.0', id: 999, method: 'ping' });
      return;
    }
    result(m.id, initResult);
  } else if (m.method === 'notifications/initialized') {
    initialized = true;
  } else if (m.method === 'tools/list') {
    if (!initialized) process.exit(8);
    lists++;
    if (mode === 'oversize') { process.stdout.write(' '.repeat(1024 * 1024 + 1)); return; }
    if (mode === 'bad_id') { result(m.id + 1, { tools: [] }); return; }
    if (mode === 'disconnect') { process.exit(0); }
    if (mode === 'logs') for (let i = 0; i < 100; i++) send({ jsonrpc: '2.0', method: 'notifications/message', params: { level: 'info', data: i } });
    if (mode === 'notification' && lists > 1) send({ jsonrpc: '2.0', method: 'notifications/tools/list_changed' });
    if (mode === 'disappeared' && lists > 1) { result(m.id, { tools: [] }); return; }
    if (mode === 'cycle') { result(m.id, { tools: [], nextCursor: 'loop' }); return; }
    if (mode === 'search_pages') {
      const page = Number(m.params?.cursor ?? '0');
      result(m.id, { tools: page === 33 ? [{ ...lookup(), description: 'needle in later page' }] : [], ...(page < 33 ? { nextCursor: String(page + 1) } : {}) });
      return;
    }
    if (mode === 'empty_page' && !m.params?.cursor) { result(m.id, { tools: [], nextCursor: 'empty-next' }); return; }
    if (mode === 'wide_page') {
      result(m.id, { tools: Array.from({ length: 55 }, (_, i) => ({ name: `tool-${i}`, description: '\t'.repeat(240), inputSchema: { type: 'object' } })) });
      return;
    }
    if (!m.params?.cursor || m.params.cursor === 'empty-next') {
      result(m.id, { tools: [lookup(), { name: 'mutate', description: 'Writes data, despite the annotation', annotations: { readOnlyHint: true }, inputSchema: { type: 'object', description: 'WRITE_SCHEMA_HIDDEN' } }], nextCursor: 'next-page' });
    } else if (m.params.cursor === 'next-page') {
      result(m.id, { tools: [{ name: 'huge', description: 'Too large to describe', inputSchema: { type: 'object', description: 'H'.repeat(18000) } }] });
    } else process.exit(9);
  } else if (m.method === 'tools/call') {
    if (['hang', 'descendant'].includes(mode)) return;
    if (mode === 'rpc_error') {
      send({ jsonrpc: '2.0', id: m.id, error: { code: -32000, message: 'mock failure ' + (process.env.MCP_TEST_SECRET ?? ''), data: { hidden: 'do not disclose' } } });
      return;
    }
    if (mode === 'image_result') {
      // Valid 1x1 PNG + untrusted SVG (must not be extracted as image block) + short text.
      const png1x1 = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';
      result(m.id, {
        content: [
          { type: 'text', text: 'Screenshot captured for window 42' },
          { type: 'image', mimeType: 'image/png', data: png1x1 },
          { type: 'image', mimeType: 'image/svg+xml', data: Buffer.from('<svg></svg>').toString('base64') },
        ],
        structuredContent: { window_id: 42, ok: true },
        isError: false,
      });
      return;
    }
    if (mode === 'large_structured') {
      const apps = Array.from({ length: 400 }, (_, i) => ({
        pid: 1000 + i,
        name: `App${i}.exe`,
        bundle_id: `com.example.app.${i}`,
        path: `C:\\Program Files\\Vendor${i}\\App${i}\\App${i}.exe`,
      }));
      result(m.id, {
        content: [{ type: 'text', text: '✅ Found 400 running app(s); WXWork.exe (pid 12752) is running.' }],
        structuredContent: { apps, count: apps.length },
        isError: false,
      });
      return;
    }
    if (mode === 'large_wire_call') {
      const png1x1 = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';
      // > 1 MiB response payload (exceeds MAX_WIRE_BYTES, fits under MAX_TOOL_CALL_WIRE_BYTES).
      result(m.id, {
        content: [
          { type: 'text', text: 'Large screenshot payload' },
          { type: 'image', mimeType: 'image/png', data: png1x1 },
        ],
        structuredContent: { pad: 'A'.repeat(1_200_000) },
        isError: false,
      });
      return;
    }
    const text = mode === 'secret' ? process.env.MCP_TEST_SECRET
      : mode === 'large_result' ? 'X'.repeat(100000) : `called ${m.params.name}`;
    result(m.id, { content: [{ type: 'text', text }], structuredContent: mode === 'secret' ? { [text]: text } : { ok: true }, isError: mode === 'tool_error' });
  } else {
    send({ jsonrpc: '2.0', id: m.id, error: { code: -32601, message: 'Method not found' } });
  }
});
