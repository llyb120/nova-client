import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import ts from "typescript";

// 不挂载 Solid/Tauri：直接跑 src/modelEfforts.ts 的档位换算。
const js = ts.transpileModule(
  readFileSync(new URL("../src/modelEfforts.ts", import.meta.url), "utf8"),
  { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.None } },
).outputText;
const { stepEffort, foldEfforts, acpVariants, watchAltWheel } = new Function("exports", `${js}\nreturn { stepEffort, foldEfforts, acpVariants, watchAltWheel };`)({});

test("ACP parenthesized effort levels fold without changing wire IDs", () => {
  const base = 'gemini-4-hydrogen';
  const choices = ['XHigh', 'Low', 'Medium', 'High'].map(e => ({value: `${base}-${e.toLowerCase()}`, name: `Gemini 4 Hydrogen (${e})`}));
  choices.push({ value: base, name: 'Gemini 4 Hydrogen' }, { value: 'other-medium', name: 'Other (Medium)' });
  const variants = acpVariants(choices);
  const flat = choices.map(m => ({value: m.value, title: m.value, label: variants.has(m.value) ? m.name.replace(/ \((\w+)\)$/, ' · $1') : m.name}));
  const [parent, other] = foldEfforts(flat, false, v => v, v => v, new Map([[base, 'medium']]), variants);
  assert.equal(other.value, 'other-medium');
  assert.equal(parent.title, base);
  assert.equal(parent.label, 'Gemini 4 Hydrogen');
  assert.equal(parent.selectedLabel, 'Gemini 4 Hydrogen · Medium');
  assert.deepEqual(parent.efforts.map(e => e.value), ['low', 'medium', 'high', 'xhigh'].map(e => `${base}-${e}`));
});

test("agy folds variant-only catalogs without inventing selectable IDs", () => {
  const choices = [
    ...[['gemini-4-neon', 'Gemini 4 Neon', ['low','medium','high','xhigh']],
        ['claude-opus-5-5', 'Claude Opus 5.5', ['low','high']],
        ['gpt-oss-120b', 'GPT-OSS 120B', ['medium']]].flatMap(([id, name, efforts]) =>
      efforts.map(e => ({value: `${id}-${e}`, name: `${name} (${e})`}))),
    {value: 'gemini-pro-orchestrator-neon', name: 'Orchestrator (Neon)'},
  ];
  const variants = acpVariants(choices);
  const flat = choices.map(m => ({value: `encoded:${m.value}`, title: m.value, favoriteId: `fav:${m.value}`,
    label: variants.has(m.value) ? m.name.replace(/ \((\w+)\)$/, ' · $1') : m.name}));
  const options = foldEfforts(flat, false, v => `encoded:${v}`, v => `fav:${v}`, new Map([['gemini-4-neon','high']]), variants);
  assert.deepEqual(options.map(o => o.efforts?.length ?? 0), [4, 2, 1, 0]);
  assert.equal(options[0].value, 'encoded:gemini-4-neon-high');
  assert.equal(options[2].selectedLabel, 'GPT-OSS 120B · medium');
  for (const parent of options) assert.ok(flat.some(o => o.value === parent.value && o.title === parent.title && o.favoriteId === parent.favoriteId));
  assert.equal(stepEffort('gemini-4-neon-high', options, 1), 'gemini-4-neon-xhigh');
});

test("native folding respects exact provider IDs, consistent catalog names and opaque paths", () => {
  const choices = [
    {value:"a/same-high", name:"Sky (High)"}, {value:"a/same-low", name:"Land (Low)"},
    {value:"a/other", name:"Original"}, {value:"a/other-high", name:"Different (High)"},
    {value:"b/same-high", name:"Sky (High)"}, {value:"a/team/variant/high", name:"Opaque ID"},
  ];
  const variants = acpVariants(choices);
  assert.deepEqual([...variants], [["b/same-high", ["b/same","high"]]]);
  const options = foldEfforts(choices.map(c=>({title:c.value,value:c.value,label:c.name})),
    true,v=>v,v=>v,new Map(),variants,new Set(choices.map(c=>c.value)));
  assert.deepEqual(options.map(o=>o.value), choices.map(c=>c.value));
  assert.equal(options.at(-1).efforts, undefined);
});

test("a declared display base survives separators in providers, models and custom effort labels", () => {
  const base = "Route / EU · Team / Writer / Alpha · Classic";
  const flat = [
    {value:"p/m/variant/special", title:"p/m/variant/special", label:base+" · Pro · Fast", effortBaseLabel:base},
    {value:"p/m/variant/low", title:"p/m/variant/low", label:base, effortBaseLabel:base},
  ];
  const [model] = foldEfforts(flat,true,v=>v,v=>v);
  assert.equal(model.label,base);
  assert.deepEqual(model.efforts.map(v=>v.label),[base+" · low",base+" · Pro · Fast"]);
});

const effort = (name) => ({ value: `p/m/variant/${name}`, label: `M · ${name}`, title: `p/m/variant/${name}` });
const model = (selectedLabel) => ({
  value: "p/m",
  label: "M",
  title: "p/m",
  selectedLabel,
  efforts: [effort("low"), effort("high"), effort("max")],
});

test("Alt+滚轮在强度档之间移动，两端不越界", () => {
  const options = [model("M · high")];
  assert.equal(stepEffort("p/m/variant/high", options, 1), "p/m/variant/max");
  assert.equal(stepEffort("p/m/variant/high", options, -1), "p/m/variant/low");
  assert.equal(stepEffort("p/m/variant/max", options, 1), null);
  assert.equal(stepEffort("p/m/variant/low", options, -1), null);
  // 裸模型（后端默认强度）从选择器标注的默认档起算。
  assert.equal(stepEffort("p/m", options, 1), "p/m/variant/max");
  assert.equal(stepEffort("p/m", options, -1), "p/m/variant/low");
});

test("没有强度档、只有一档或不是当前模型时不切换", () => {
  assert.equal(stepEffort("x/y", [{ value: "x/y", label: "Y", title: "x/y" }], 1), null);
  const single = [{ value: "x/y", label: "Y", title: "x/y", selectedLabel: "Y", efforts: [effort("high")] }];
  assert.equal(stepEffort("x/y", single, 1), null);
  assert.equal(stepEffort("x/y", [], 1), null);
  assert.equal(stepEffort("other/model", [model("M · high")], 1), null);
});

test("watchAltWheel 仅在按住 Alt 期间挂载非 passive wheel 监听，松开或失焦立即卸载", () => {
  const listeners = new Map();
  const rootListeners = new Map();
  const makeTarget = (map) => ({
    addEventListener(type, fn, opts) {
      if (!map.has(type)) map.set(type, []);
      map.get(type).push({ fn, opts });
    },
    removeEventListener(type, fn) {
      const list = map.get(type);
      if (!list) return;
      map.set(type, list.filter((entry) => entry.fn !== fn));
    },
    emit(type, event) {
      for (const entry of [...(map.get(type) ?? [])]) entry.fn(event);
    },
  });
  const fakeWindow = makeTarget(listeners);
  const fakeRoot = makeTarget(rootListeners);
  const fakeDoc = {
    hidden: false,
    documentElement: fakeRoot,
    addEventListener() {},
    removeEventListener() {},
  };
  const prevWindow = globalThis.window;
  const prevDocument = globalThis.document;
  globalThis.window = fakeWindow;
  globalThis.document = fakeDoc;
  try {
    const steps = [];
    const dispose = watchAltWheel((delta) => steps.push(delta));
    assert.equal((listeners.get("wheel") ?? []).length, 0, "未按 Alt 时不得挂载阻塞式 wheel 监听");

    fakeWindow.emit("keydown", { key: "Alt", altKey: true });
    assert.equal((listeners.get("wheel") ?? []).length, 1, "按下 Alt 后应挂载 wheel 监听");
    assert.equal(listeners.get("wheel")[0].opts?.passive, false);

    let prevented = false;
    fakeWindow.emit("wheel", { altKey: true, deltaMode: 0, deltaY: 100, preventDefault() { prevented = true; } });
    assert.equal(prevented, true);
    assert.deepEqual(steps, [1]);

    fakeWindow.emit("keyup", { key: "Alt", altKey: false });
    assert.equal((listeners.get("wheel") ?? []).length, 0, "松开 Alt 后应立即卸载 wheel 监听");

    fakeWindow.emit("keydown", { key: "Alt", altKey: true });
    assert.equal((listeners.get("wheel") ?? []).length, 1);
    fakeWindow.emit("blur", {});
    assert.equal((listeners.get("wheel") ?? []).length, 0, "窗口失焦时应卸载 wheel 监听");

    fakeRoot.emit("pointerenter", { altKey: true });
    assert.equal((listeners.get("wheel") ?? []).length, 1, "按住 Alt 移入窗口应挂载 wheel 监听");
    dispose();
    assert.equal((listeners.get("wheel") ?? []).length, 0);
  } finally {
    globalThis.window = prevWindow;
    globalThis.document = prevDocument;
  }
});
