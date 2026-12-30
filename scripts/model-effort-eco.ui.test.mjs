// The matching Rust test asserts the complete picker values/labels from /models and models.dev.
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import {chromium} from "playwright-core";
import {createServer} from "vite";
import {nativeFixture} from "./bot-entry-fixture.mjs";
import {testHostStore} from "./bot-store-fixture.mjs";

const input=JSON.parse(await readFile(new URL("./fixtures/model-effort-eco.json",import.meta.url),"utf8"));
const options=process.env.NOVA_TEST_MODEL_CHOICES
  ? JSON.parse(await readFile(process.env.NOVA_TEST_MODEL_CHOICES,"utf8"))
  : input.pickerChoices.map(([value,name])=>({value,name}));
assert.deepEqual(options.map(({value,name})=>[value,name]),input.pickerChoices);
const server=await createServer({logLevel:"error",cacheDir:"tmp/eco-picker-vite",server:{host:"127.0.0.1",port:0}});
const store=testHostStore();
let browser;
try {
  await server.listen();
  browser=await chromium.launch({executablePath:process.env.TEST_BROWSER||process.env.CHROMIUM_PATH,headless:true});
  const page=await browser.newPage({viewport:{width:1280,height:840}});
  // A cold Vite transform on a shared CI runner can precede the first Home render.
  page.setDefaultTimeout(60000);
  page.setDefaultNavigationTimeout(120000);
  await page.route("**/*",r=>new URL(r.request().url()).hostname==="127.0.0.1"?r.continue():r.abort());
  await page.exposeFunction("nativeBotStore",store.run);
  await page.addInitScript({content:`(${nativeFixture.toString()})(); {
    const native=window.__TAURI_INTERNALS__, invoke=native.invoke;
    native.invoke = (cmd,args) => cmd === "get_model_options" ? Promise.resolve({agentKind:"lyra",configOptions:[{id:"model",options:${JSON.stringify(options)}}]}) : invoke(cmd,args);
    if (!sessionStorage.getItem("eco-seeded")) {
      localStorage.setItem("fd:lastUsedModel","od/writer");
      sessionStorage.setItem("eco-seeded","1");
    }
  }`});
  await page.goto(server.resolvedUrls.local[0],{waitUntil:"domcontentloaded"});
  const trigger=page.locator(".home-composer button.pill").filter({hasText:"模型："}).first();
  async function drill(name) {
    await trigger.click();
    const menu=page.locator(".sel-pop:visible");
    if (await menu.locator(".sel-back").count()) await menu.locator(".sel-back").click();
    await menu.locator(".sel-group-row").getByText(name,{exact:true}).click();
    return menu;
  }
  const groups=["kimi k3.2 flash eco","kimi k3.2 flash"];
  for (const [model,pid,vendor,effort] of [[groups[0],"od","OpenDesign","High"],[groups[0],"mengjia","梦嘉","Low"],[groups[1],"od","OpenDesign","Low"]]) {
    const menu=await drill(model);
    const actual=await menu.locator(".sel-item").allTextContents();
    for(const who of ["OpenDesign","梦嘉"]) for(const level of ["Low","High"])
      assert.ok(actual.some(text=>text.includes(who)&&text.includes(level)),JSON.stringify(actual));
    const wanted=menu.locator(".sel-item").filter({hasText:vendor}).filter({hasText:effort});
    await wanted.click();
    const expected=pid+"/kimi-k3.2-flash"+(model===groups[0]?"-eco":"")+"/variant/"+effort.toLowerCase();
    assert.equal(await page.evaluate(()=>localStorage.getItem("fd:lastUsedModel")),expected);
    await page.reload({waitUntil:"domcontentloaded"});
    await trigger.waitFor();
    assert.equal(await page.evaluate(()=>localStorage.getItem("fd:lastUsedModel")),expected);
    assert.match(await trigger.innerText(),new RegExp(effort));
  }
  const menu=await drill("writer");
  const plain=await menu.locator(".sel-item").allTextContents();
  assert.equal(plain.length,2);assert.ok(plain.every(x=>!/high|low|max/i.test(x)));
  console.log("PASS real Nova Home picker: both vendors × Eco Low/High, original, plain control, selection persisted after reload");
} finally { await browser?.close(); await server.close(); }
