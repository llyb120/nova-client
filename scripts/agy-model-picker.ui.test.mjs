// Exercise the actual Home and Settings pickers via a synthetic native bridge, never a real account.
import assert from "node:assert/strict";
import {chromium} from "playwright-core";
import {createServer} from "vite";
import {nativeFixture} from "./bot-entry-fixture.mjs";
import {testHostStore} from "./bot-store-fixture.mjs";

const account = "AGY · demo (account-a)", other = "AGY · demo (account-b)";
function row(pid, provider, id, model, native = true) {
  return {value: pid + "/" + id, name: provider + " / " + model,
    _meta: {"nova.ai/pickerProvider": provider, "nova.ai/pickerModel": model, "nova.ai/nativeAcp": native}};
}
const choices = [
  row("one",account,"G4/Hydrogen","Gemini 4 Hydrogen"),
  row("two",other,"G4/Hydrogen","Gemini 4 Hydrogen"),
  row("one",account,"opus","Claude Opus 5.5"),
  row("one",account,"gemini-neon","Gemini 4 Neon"),
  row("one",account,"gemini-3-neon","Gemini 3 Neon"),
  row("http","Ordinary","writer-1","Writer 1",false),
  row("http","Ordinary","writer-2","Writer 2",false),
  row("one",account,"cross-3","Cross Family 3"),
  row("http","Ordinary","cross-2","Cross Family 2",false),
  row("one",account,"gemini-neon-low","Gemini 4 Neon (Low)"),
  row("one",account,"gemini-neon-default","Gemini 4 Neon (Default)"),
  row("one",account,"gemini-neon-high","Gemini 4 Neon (High)"),
  row("two",other,"gemini-neon-high","Gemini 4 Neon (High)"),
  row("two",other,"sparse-low","Sparse (Low)"), row("two",other,"sparse-high","Sparse (High)"),
  row("one",account,"orchestrator-neon","Orchestrator (Neon)"),
  row("one",account,"native-alias-high","Solo"),
  row("one",account,"unchanged","Standalone (High)"),
  row("one",account,"Case","Upper Alias"), row("one",account,"case","Lower Alias"),
  row("http","Region / Edge · North","Opaque","Tool / Chat · Fast",false),
  row("http","Region / Edge · North","product-high","Product (High)",false),
  {value:"peer/legacy",name:"Gateway / EU · Team / Legacy · Stable"},
];
const server=await createServer({logLevel:"error",cacheDir:"tmp/agy-picker-vite",server:{host:"127.0.0.1",port:0}});
const store=testHostStore();
let browser, page;
try {
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH,headless:true});
  page=await browser.newPage({viewport:{width:1280,height:840}});
  page.setDefaultTimeout(60000);
  page.setDefaultNavigationTimeout(120000);
  page.on("pageerror", error => console.error("browser:", error.message));
  await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
  await page.exposeFunction("nativeBotStore",store.run);
  await page.addInitScript({content:`(${nativeFixture.toString()})(); {
    const native=window.__TAURI_INTERNALS__, invoke=native.invoke;
    native.invoke=(cmd,args)=>cmd==="get_model_options"
      ? Promise.resolve({agentKind:"lyra",configOptions:[{id:"model",options:${JSON.stringify(choices)}}]}) : invoke(cmd,args);
  }`});
  await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
  const trigger=page.locator(".home-composer button.pill").filter({hasText:"模型："}).first();
  const menu=page.locator(".sel-pop:visible");
  const open=async(button=trigger)=>{
    await button.click(); await menu.waitFor();
    if(await menu.locator(".sel-back").count()) await menu.locator(".sel-back").click();
    await menu.locator(".sel-group-row").first().waitFor();
  };
  const group=label=>menu.locator(".sel-group-row").getByText(label,{exact:true});
  const rows=()=>menu.locator(".sel-item");
  await open();
  const top=await menu.locator(".sel-group-row").allTextContents();
  for(const expected of ["Gemini 4 Hydrogen","Gemini 4 Neon","Gemini 3 Neon","Writer 2","Cross Family 2","Cross Family 3","Claude Opus 5.5","Orchestrator (Neon)","Solo",
    "Standalone (High)","Upper Alias","Lower Alias","Tool / Chat · Fast","Product (High)","Legacy · Stable"]) {
    assert.ok(await group(expected).count(),`Missing group ${expected}; actual: ${top.join(" | ")}`);
  }
  assert.equal(await group("AGY").count(),0);
  assert.equal(await group("Writer 1").count(),0); // The HTTP latest-version policy is unchanged.
  await menu.locator("input").fill("hydrogen");
  await group("Gemini 4 Hydrogen").click();
  assert.equal(await rows().count(),2);
  await rows().filter({hasText:other}).click();
  assert.equal(await page.evaluate(()=>localStorage.getItem("fd:lastUsedModel")),"two/G4/Hydrogen");

  await open(); await group("Gemini 4 Neon").click();
  assert.equal(await rows().count(),5);
  const bare=rows().and(page.locator('[title="one/gemini-neon"]'));
  await bare.locator(".sel-favorite").click();
  await bare.click();
  assert.equal(await page.evaluate(()=>localStorage.getItem("fd:lastUsedModel")),"one/gemini-neon");
  await open(); await group("Gemini 4 Neon").click();
  await rows().filter({hasText:"Default"}).click();
  assert.equal(await page.evaluate(()=>localStorage.getItem("fd:lastUsedModel")),"one/gemini-neon-default");
  assert.match(await trigger.innerText(),/Gemini 4 Neon · Default/);
  await open(); await group("Gemini 4 Neon").click();
  const high=rows().filter({hasText:account}).filter({hasText:"High"});
  await high.locator(".sel-favorite").click();
  await high.click();
  assert.equal(await page.evaluate(()=>localStorage.getItem("fd:lastUsedModel")),"one/gemini-neon-high");
  await page.reload({waitUntil:"domcontentloaded"}); await trigger.waitFor();
  assert.match(await trigger.innerText(),/Gemini 4 Neon · High/);
  await open(); await group("收藏").click();
  const starred=rows().filter({has:page.locator(".sel-favorite.active")});
  assert.equal(await starred.count(),2);
  assert.deepEqual((await starred.evaluateAll(es=>es.map(e=>e.title))).sort(),["one/gemini-neon","one/gemini-neon-high"]);
  await starred.filter({hasText:"High"}).click();

  await open(); await group("Sparse").click();
  assert.equal(await rows().count(),2); // The two real tiers, no invented bare entry.
  for(const tier of ["Low","High"]) await rows().filter({hasText:tier}).locator(".sel-favorite").click();
  assert.equal(await menu.locator(".sel-favorite.active").count(),2);
  await rows().filter({hasText:"High"}).click();
  assert.equal(await page.evaluate(()=>localStorage.getItem("fd:lastUsedModel")),"two/sparse-high");

  // A roaming/relay peer supplies its own source; don't read local options or synthesize base wire IDs.
  const remote=await page.evaluate(async choices=>{
    const {groupedModelOptions,stepModelEffort,modelOptionsOf}=await import("/src/components/ConfigSelects.tsx");
    const source={agentKind:"lyra",configOptions:[{id:"model",options:choices.filter(x=>x.value.startsWith("two/")||x.value.startsWith("peer/"))}]};
    return {
      groups:groupedModelOptions("lyra",source).map(g=>[g.group,g.items.map(o=>o.value)]),
      selectable:modelOptionsOf("lyra",false,source,true).map(o=>o.value),
      next:stepModelEffort("lyra","one/gemini-neon-low",1,{agentKind:"lyra",configOptions:[{id:"model",options:choices}]}),
    };
  },choices);
  assert.ok(remote.groups.some(([g,ids])=>g==="Gemini 4 Neon"&&ids.join()==="two/gemini-neon-high"));
  assert.ok(remote.groups.every(([,ids])=>ids.every(v=>!v.startsWith("one/"))));
  assert.ok(remote.selectable.includes("two/gemini-neon-high"));assert.ok(!remote.selectable.includes("two/gemini-neon"));
  assert.equal(remote.next,"one/gemini-neon-high");

  await page.getByTitle("设置",{exact:true}).first().click();
  await page.getByRole("button",{name:"场景模型",exact:true}).click();
  const scene=page.locator(".stage-model-row button.pill").first();
  await open(scene); await group("Gemini 4 Neon").click();
  await rows().filter({hasText:other}).filter({hasText:"High"}).click();
  assert.ok((await scene.innerText()).includes(other));
  console.log("PASS real Home + scene Settings: grouped per model, account + exact native SKU, bare and tier-only SKUs, native/HTTP version policy, search, favorite/reload, separators, case and remote options");
} catch(error) {
  if(page) console.error("page state:", await page.locator("body").innerText({timeout:2000}).catch(()=>"<unavailable>"));
  throw error;
} finally { await browser?.close(); await server.close(); }
