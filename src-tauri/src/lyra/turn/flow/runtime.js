// One context per run. No native callbacks. Only Rust can dispatch a request.
// We drain the JS job queue between push() and pull(), even across model turns.
Object.defineProperty(globalThis, "__novaFlow", { value: (() => {
  "use strict";
  // No reason to let a program block a worker on an atomic wait.
  delete globalThis.Atomics;
  delete globalThis.SharedArrayBuffer;
  const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
  const pending = new Map();
  const questions = new Map();
  let tasks, completed = 0, nextId = 0;
  const requests = [];
  let orphaned = false, learning = false, terminal = false;
  const encode = JSON.stringify;
  const decode = JSON.parse;

  function start({ code, items, learn, terminalReview }) {
    terminal = terminalReview === true;
    learning = learn === true;
    if (tasks) throw Error("Flow already started");
    const program = new AsyncFunction("item", "index", "call", "decide", '"use strict";\n' + code);
    tasks = items.map((item, index) => {
      const task = { index };
      let busy = false;
      function block(register) {
        if (busy || task.finished) throw Error("await each call()/decide() before the next");
        busy = true;
        return new Promise(resolve => register(value => {
          busy = false;
          resolve(value);
        }));
      }
      function call(name, args = {}) {
        // Freeze arguments at the call site, before any other lane can mutate them.
        const request = decode(encode({ id: ++nextId, name, args, lane: learning ? index : undefined }));
        return block(resolve => {
          pending.set(request.id, resolve);
          requests.push(request);
        });
      }
      function decide(key, evidence = null) {
        if (typeof key !== "string" || !key.trim() || key.length > 120) {
          throw Error("decide requires a short, non-empty group key");
        }
        const sample = encode(evidence);
        if (!sample || sample.length > 4096) throw Error("reduce decide evidence to 4096 characters");
        return block(resolve => {
          if (!questions.has(key)) questions.set(key, []);
          questions.get(key).push({ index, sample, resolve });
        });
      }
      program(item, index, call, decide).then(value => {
        if (busy) throw Error("unawaited operation");
        const result = encode(value ?? null);
        if (result.length > 65536) throw Error("return a smaller result");
        task.value = decode(result);
      }).catch(error => {
        task.error = String(error).slice(0, 512) || "script failed";
      }).then(() => {
        if (busy) orphaned = true;
        task.finished = true;
        completed++;
      });
      return task;
    });
  }

  function push(raw) {
    const frame = decode(raw);
    if (frame.code !== undefined) return start(frame);
    if (frame.results) {
      for (const { id, value } of frame.results) {
        const resolve = pending.get(id);
        if (!resolve) throw Error("unknown tool reply");
        pending.delete(id);
        resolve(value);
      }
      return;
    }
    for (const [key, group] of questions) {
      if (!Object.prototype.hasOwnProperty.call(frame.answers, key)) throw Error("missing answer");
      const answer = encode(frame.answers[key]);
      for (const lane of group) lane.resolve(decode(answer));
    }
    questions.clear();
  }

  function pull() {
    if (orphaned) {
      throw Error("unawaited operation");
    }
    if (requests.length) return encode({ requests: requests.splice(0, 8) });
    if (pending.size) throw Error("missing tool replies");
    const blocked = [...questions.values()].reduce((n, g) => n + g.length, 0);
    if (completed + blocked !== tasks.length) throw Error("unresolved promise, use await call() or decide()");
    if (blocked) {
      const groups = [...questions].map(([key, group]) => ({
        key, count: group.length,
        samples: group.slice(0, 3).map(({ index, sample }) => ({ index, evidence: decode(sample) }))
      }));
      // Host continuations end at decide(). Return completed lanes alongside
      // unresolved groups in this receipt. No synthetic answers or resume.
      if (terminal) {
        for (const [key, group] of questions) {
          for (const lane of group) tasks[lane.index].error = key;
        }
        return encode({ review: groups, results: tasks.map(({index, value, error}) => ({index, value, error})) });
      }
      // Send all members to the host for fingerprinting. Never reuse a decision
      // from just the three display samples, or from missing/oversized evidence.
      if (learning) {
        let remaining = 96 * 1024;
        for (const entry of groups) {
          const group = questions.get(entry.key);
          if (group.some(x => x.sample === "null" || x.sample === '""')) continue;
          const proof = group.map(({ index, sample }) => [index, sample]);
          const size = encode(proof).length;
          if (size <= remaining) {
            entry.proof = proof;
            remaining -= size;
          }
        }
      }
      return encode({ groups, completed, blocked });
    }
    return encode({ results: tasks.map(({index, value, error}) => ({index, value, error})) });
  }
  return Object.freeze({ push, pull });
})() });
