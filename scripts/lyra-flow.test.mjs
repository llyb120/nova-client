import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { setImmediate } from 'node:timers/promises'
import { test } from 'node:test'
import vm from 'node:vm'

// Test the bundled mailbox with fixed programs. Production uses QuickJS and
// validates every request again in Rust. Node never runs provider-supplied code.
const source = await readFile(new URL('../src-tauri/src/lyra/turn/flow/runtime.js', import.meta.url), 'utf8')

function fixture() {
  const sandbox = vm.createContext({})
  vm.runInContext(source, sandbox)
  const api = sandbox.__novaFlow
  return async frame => {
    api.push(JSON.stringify(frame))
    await setImmediate()
    return JSON.parse(api.pull())
  }
}

for (const n of [10, 100, 1000]) {
  test(n + ' reads, one decision batch, no replays', async () => {
    const step = fixture()
    const items = Array.from({ length: n }, (_, index) => index)
    let frame = await step({
      items,
      code: [
        'const r = await call("read", {path:String(item)});',
        'if (item%10 >= 2) return r.text;',
        'const answer = await decide(item%10 ? "B" : "A", {item});',
        'return r.text + answer;'
      ].join('\n')
    })
    const seen = new Set()
    while (frame.requests) {
      assert.ok(frame.requests.length > 0 && frame.requests.length <= 8)
      const results = frame.requests.map(({id, name, args}) => {
        assert.equal(name, 'read')
        assert.equal(seen.has(args.path), false)
        seen.add(args.path)
        return {id, value:{ok:true, text:args.path}}
      })
      frame = await step({results})
    }
    assert.equal(seen.size, n)
    assert.equal(frame.completed, 0.8 * n)
    assert.equal(frame.blocked, 0.2 * n)
    assert.deepEqual(frame.groups.map(g => g.count), [n/10, n/10])
    assert.ok(frame.groups.every(g => g.samples.length <= 3))
    const final = await step({answers:{A:'a', B:'b'}})
    assert.deepEqual(final.results.map(r => r.value), items.map(i => String(i) + (['a','b'][i%10] ?? '')))
  })
}

test('data-dependent native calls after two stops preserve each lane', async () => {
  const step = fixture()
  let frame = await step({ items:['x','y'], code:
    "let a=await decide('dir',item);a.push(item);let r=await call('read',{path:a.join('/')});return [a,await decide('line',r.text)]"
  })
  assert.equal(frame.groups[0].key,'dir')
  frame = await step({answers:{dir:['root']}})
  assert.deepEqual(frame.requests.map(r => r.args.path), ['root/x','root/y'])
  frame = await step({results:frame.requests.map(r => ({id:r.id,value:{text:'data'}}))})
  assert.equal(frame.groups[0].key,'line')
  frame = await step({answers:{line:5}})
  assert.deepEqual(frame.results.map(r => r.value),[[['root','x'],5],[['root','y'],5]])
})

test('errors are per item, never silently removed', async () => {
  const step = fixture()
  const frame = await step({items:[1,2,3], code:'if (item===2) throw Error("failed"); return item'})
  assert.match(frame.results[1].error,/failed/)
  assert.equal(frame.results[2].value,3)
})

test('disallow floating tool calls and permanently pending promises', async () => {
  for (const code of ['call("read",{}); return 1','await new Promise(()=>{})']) {
    await assert.rejects(fixture()({items:[1], code}), /unawaited|unresolved/)
  }
})

test('the JS realm has no Node or browser APIs', async () => {
  const frame = await fixture()({items:[null], code:'return [typeof process, typeof require, typeof fetch, typeof document, typeof Atomics, typeof SharedArrayBuffer]'})
  assert.deepEqual(frame.results[0].value, Array(6).fill('undefined'))
})

test('a floating request in one lane is rejected before dispatching the batch', async () => {
  await assert.rejects(fixture()({
    items:[1,2],
    code:'if(item===1){call("read",{});return 1} return await decide("test",item)'
  }), /unawaited/)
})

test('same key on the next decision boundary asks again and has fresh evidence', async () => {
  const step = fixture()
  const first = await step({items:[1,2], code:"const a=await decide('pick',item);return await decide('pick',a+item)"})
  assert.equal(first.groups[0].count,2)
  const next = await step({answers:{pick:5}})
  assert.deepEqual(next.groups[0].samples.map(s=>s.evidence),[6,7])
  const last = await step({answers:{pick:2}})
  assert.deepEqual(last.results.map(r=>r.value),[2,2])
})

test('documented requests read real files and resume with the documented answer', async () => {
  const docs = await readFile(new URL('../docs/lyra-flow.md', import.meta.url), 'utf8')
  const [head, count, reply] = [...docs.matchAll(/\x60{3}json\n([^\x60]+)\x60{3}/g)].map(m => JSON.parse(m[1]))
  const read = fixture()
  const first = await read(head)
  const results = await Promise.all(first.requests.map(async ({id,args}) => {
    const url = new URL('../' + args.path, import.meta.url)
    assert.ok(['README.md','package.json','src-tauri/Cargo.toml'].includes(args.path))
    const lines = (await readFile(url, 'utf8')).split('\n').slice(0,args.limit)
    return {id,value:{ok:true,text:lines.map((line,i) => (i+1)+'|'+line).join('\n')}}
  }))
  const final = await read({results})
  assert.deepEqual(final.results.map(r => r.value.path), head.items)
  assert.ok(final.results.every(r => r.value.first.startsWith('1|')))
  const decide = fixture()
  assert.equal((await decide(count)).groups[0].count,2)
  assert.deepEqual((await decide(reply)).results.map(r => r.value), [2,1,2])
})

test('Learn fingerprints the entire decision group even when the display samples match', async () => {
  async function check(last) {
    const step = fixture()
    const reads = await step({
      learn: true, items: ['a', 'b', 'c', 'd'],
      code: "const r=await call('read',{path:item});return await decide('kind',r.text)"
    })
    assert.deepEqual(reads.requests.map(r => r.lane), [0, 1, 2, 3])
    const {groups} = await step({
      results: reads.requests.map(({id, lane}) => ({id, value:{ok:true,text:lane === 3 ? last : 'same'}}))
    })
    return groups[0]
  }
  const a = await check('original')
  const b = await check('changed')
  assert.deepEqual(a.samples, b.samples)
  assert.equal(a.proof.length, 4)
  assert.notDeepEqual(a.proof, b.proof)
})

test('Learn declines missing and oversized evidence without dropping any questions', async () => {
  const step = fixture()
  const {groups, blocked} = await step({
    learn: true, items: Array(42).fill(0),
    code: "return index ? await decide('large','a'.repeat(3900)) : await decide('empty')"
  })
  assert.equal(blocked, 42)
  assert.equal(groups.length, 2)
  assert.ok(groups.every(group => !('proof' in group)))
  const output = await step({answers:{large:1,empty:2}})
  assert.equal(output.results.length, 42)
})

test('terminal host decisions deliver successful evidence and group exceptions without a resume', async () => {
  const step = fixture()
  const { requests } = await step({
    terminalReview: true, items: ['a','b','c','d'],
    code: "const r=await call('read',{path:item});if(r.ok)return r.text;return decide('check',item)"
  })
  const out = await step({results: requests.map(({id,args}) =>
    ({id,value:{ok:args.path==='c',text:'kept'}}))})
  assert.equal(out.review.length,1)
  assert.equal(out.review[0].count,3)
  assert.deepEqual(out.review[0].samples.map(s=>s.evidence),['a','b','d'])
  assert.equal(out.results[2].value,'kept')
  assert.equal(out.results.filter(r=>r.error==='check').length,3)
  assert.equal(out.groups,undefined)
})
