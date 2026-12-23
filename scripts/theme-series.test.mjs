// Exercise the real home, appearance dialog and sidebar with only native IPC stubbed.
import assert from 'node:assert/strict';
import { mkdir, writeFile, rm } from 'node:fs/promises';
import { createServer } from 'vite';
import { chromium } from 'playwright-core';
import { checkJeanneBattle } from './jeanne-battle.mjs';

const name = `theme-series-${process.pid}`;
const output = process.env.TEST_OUTPUT_DIR;
let server, browser;
try {
  await writeFile(`${name}.html`, `<!doctype html><html lang="zh-CN"><meta charset="utf-8"><link rel="icon" href="data:,"><body><div id="root"></div><script type="module" src="/${name}.tsx"></script></body></html>`);
  await writeFile(`${name}.tsx`, `
    import { createSignal, Show, flush } from 'solid-js';
    import { Portal, render } from '@solidjs/web';
    import { ChatView } from './src/components/ChatView';
    import { createBlankTarget, createBlankStage, setNewSessionDelegateDraft } from './src/orchestrator';
    import { HomeView } from './src/components/HomeView';
    import { SessionSearchModal } from './src/components/SessionSearchModal';
    import { allSessionsOpen, closeAllSessionsModal, activateTab } from './src/sessionTabsStore';
    import { SessionTabs } from './src/components/SessionTabs';
    import { TitleBar } from './src/components/TitleBar';
    import { Sidebar } from './src/components/Sidebar';
    import { SkyBackdrop, visibleSky } from './src/components/SkyBackdrop';
    import { SettingsModal } from './src/components/SettingsModal';
    import { initTheme, setState, state } from './src/store';
    import { THEMES, THEME_SERIES } from './src/themes';
    import '@fontsource-variable/inter';
    import '@fontsource-variable/jetbrains-mono';
    import './src/app.css';
    initTheme();
    const [split, setSplit] = createSignal(false);
    const [tab, setTab] = createSignal('');
    const home = () => !state.currentId;
    const titles = ['轻量版界面微调', '整理项目文档', '接入模型选择器', '检查版本更新', '项目结构梳理', '检查窗口布局'];
    flush(() => setState(s => {
      s.settings = { lyraEnabled: true, relayToken: '', sceneModels: {}, terminalMenus: [], autoMode: false };
      s.threads = titles.map((title, i) => ({ id: 'id'+i, title, agentKind: 'lyra', cwd: 'D:/code/nova', createdAt: 1, updatedAt: 1 }));
    }));
    const route = enabled => flush(() => {
      setState(s => {
        s.currentId = enabled ? null : 'id0';
        s.title = titles[0];
        s.agentKind = 'lyra';
        s.cwd = 'D:/code/nova';
        s.items = enabled ? [] : [
          {id:1, type:'user', text:'帮我整理一下这段钢琴二重奏的结构。', ts:1},
          {id:2, type:'assistant', text:'整段有 **16 小节**。高声部先奏出主题，低声部在下一拍应答。\\n\\n- 第一声部由红莉栖领奏\\n- 第二声部是真帆的回应\\n\\n> 最后的长音落在同一个和弦里。', ts:2},
          {id:3, type:'turn', ts:2, durationMs:2000, stopReason:'end_turn'},
          {id:4, type:'user', text:'怎样表示每个小节的旋律？', ts:3},
          {id:5, type:'assistant', text:'用音高数组保存每个声部，0 表示休止。\\n\\n~~~js\\nconst melody = [74, 76, 77, 81, 79, 77];\\n~~~', ts:4},
          {id:6, type:'turn', ts:5, durationMs:3000, stopReason:'end_turn'},
        ];
      });
    });
    const draft = () => setNewSessionDelegateDraft({ enabled:true, targets:[createBlankTarget(1, {name:'长名称的会话协作者',model:'custom-model'})], stages:[createBlankStage(),createBlankStage(2)] });
    window.test = { visibleSky, setSplit, setState, setHome:route, setTab, draft, theme: () => state.theme,
      ids: THEME_SERIES.flatMap(s => s.themeIds.concat(s.hiddenTheme || [])), themes: THEMES.map(t=>t.id) };
    render(() => <div class={{ app: true, "app-in-session": !home() }}><SkyBackdrop atlas={home()}/><TitleBar tabs={<SessionTabs/>}/><div class="app-body">
      <Sidebar onOpenSettings={t=>setTab(t || 'general')} onOpenInbox={()=>{}} onOpenUpdate={()=>{}} />
      <Show when={home()} fallback={<ChatView />}><HomeView /></Show>
      <Show when={split()}><ChatView threadId="id1" focused={false}/></Show>
      </div>
      <Show when={allSessionsOpen()}><Portal>
        <SessionSearchModal onOpen={async id => { await activateTab(id,{exactThread:true}); }} onClose={closeAllSessionsModal} />
      </Portal></Show>
      <Show when={tab()}><SettingsModal initialTab={tab()} onClose={()=>setTab('')} /></Show>
      </div>, document.getElementById('root'));
  `);
  server = await createServer({ optimizeDeps: { entries: [`${name}.html`] }, server: { host: '127.0.0.1', port: 21300 + process.pid % 900, strictPort: false } });
  await server.listen();
  browser = await chromium.launch({ ...(process.env.TEST_BROWSER ? {executablePath: process.env.TEST_BROWSER} : {channel:'msedge'}), headless: true });
  const page = await browser.newPage({ viewport: {width: 1440, height: 900} });
  page.setDefaultTimeout(9000);
  const errors = [], art = new Set(), fateArt = new Set();
  page.on('request', req => { if (req.url().includes('/assets/fate/')) fateArt.add(req.url().split('/').pop()); });
  page.on('pageerror', e => { errors.push(e.message); console.error(e.stack); });
  page.on('request', req => { if (req.url().includes('/assets/steins/')) art.add(req.url().split('/').pop()); });
  page.on('response', r => { if (!r.ok() && r.status() !== 304) errors.push(`${r.status()} ${r.url()}`); });
  await page.addInitScript(() => {
    window.calls = [];
    window.audio = [];
    window.sweeps = 0;
    document.addEventListener('animationstart', e => { if (e.animationName === 'sg-sweep') window.sweeps++; });
    window.AudioContext = class extends AudioContext { constructor() { super(); window.audio.push(this); } };
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {unregisterListener() {}};
    window.__TAURI_INTERNALS__ = {
      metadata: {currentWindow: {label:'main'}, currentWebview: {label:'main'}},
      transformCallback: () => 0, unregisterCallback: () => {},
      invoke: async (cmd, args) => {
        window.calls.push([cmd,args]);
        if (cmd === 'scratch_dir') return 'D:/code/nova';
        if (cmd === 'plugin:app|version') return '0.1.809';
        if (cmd.startsWith('list_') || cmd === 'get_model_options') return [];
        return null;
      },
    };
  });
  const shot = async label => {
    if (!output) return;
    await mkdir(output, {recursive:true});
    await page.evaluate(() => document.fonts.ready);
    await page.waitForTimeout(720);
    await page.screenshot({path:`${output}/${label}.png`});
  };
  const theme = id => page.waitForFunction(id => window.test.theme() === id && document.documentElement.dataset.theme === id, id);
  const gallery = async () => {
    await page.getByRole('button', {name:'外观',exact:true}).click();
    await page.locator('.theme-gallery').waitFor();
  };
  const dismiss = async () => {
    await page.evaluate(() => window.test.setTab(''));
    await page.locator('.settings-modal').waitFor({state:'detached'});
  };
  const card = id => page.locator(`.theme-series-card[data-series=${id}]`);
  const picker = page.locator('.home-theme-picker button');
  const input = page.locator('.home-composer textarea');
  const meter = page.locator('.sg-meter');
  const sweepCount = () => page.evaluate(() => window.sweeps);
  const noScore = async () => {
    assert.equal(await page.locator('.sg-runner').evaluateAll(nodes => nodes.flatMap(n => n.getAnimations()).length), 0);
    assert.equal(await page.locator('.sg-wave').isVisible(), false);
  };
  const checkReadingChange = async reading => {
    await page.waitForFunction(() => document.querySelector('.sg-tubes.is-changing') !== null);
    await page.waitForFunction(reading => document.querySelector('.sg-meter')?.getAttribute('aria-label')?.includes(reading), reading);
    assert.equal(await sweepCount(), 0);
  };
  const checkScore = async path => {
    await page.waitForFunction(path => {
      const runners = [...document.querySelectorAll('.sg-runner')];
      return runners.length === 2 && runners.every(el => el.getAnimations().some(a => a.animationName === path));
    }, path);
    const runners = page.locator('.sg-runner');
    const x = await runners.first().evaluate(el => el.getBoundingClientRect().x);
    await page.waitForFunction(x => Math.abs(document.querySelector('.sg-runner').getBoundingClientRect().x-x) > 3, x);
    const distance = await runners.evaluateAll(([a,b]) => Math.abs(a.getBoundingClientRect().x-b.getBoundingClientRect().x));
    assert.ok(distance > 100, 'The two voices should be offset by half a cycle');
  };
  // Use the actual computed foreground and surface colors, including color-mix and opacity.
  const checkContrast = async selectors => {
    // The rail color transitions between palettes. Measure the settled colors.
    await page.locator('.sidebar-rail [aria-label="新建会话"]').evaluate(el =>
      Promise.allSettled(el.getAnimations().map(animation=>animation.finished)));
    const report = await page.evaluate(selectors => {
      const ctx = document.createElement('canvas').getContext('2d', {willReadFrequently:true});
      function luminance() {
        const rgb = Array.from(ctx.getImageData(0,0,1,1).data.slice(0,3), c => {
          const v = c/255;
          return v <= .04045 ? v/12.92 : ((v+.055)/1.055)**2.4;
        });
        return .2126*rgb[0] + .7152*rgb[1] + .0722*rgb[2];
      }
      const paint = color => { ctx.fillStyle=color; ctx.fillRect(0,0,1,1); };
      return selectors.map(selector => {
        const node = document.querySelector(selector);
        if (!node) throw Error(selector);
        ctx.clearRect(0,0,1,1);
        const layers = [];
        for (let el=node;el;el=el.parentElement) layers.unshift(getComputedStyle(el).backgroundColor);
        layers.forEach(paint);
        const bg = luminance();
        paint(getComputedStyle(node).color);
        const fg = luminance();
        return [selector,(Math.max(fg,bg)+.05)/(Math.min(fg,bg)+.05)];
      });
    },selectors);
    for (const [selector,ratio] of report) assert.ok(ratio>=4.5, `${selector} contrast ${ratio}`);
    console.log(`Minimum solid color contrast ${Math.min(...report.map(([,v])=>v)).toFixed(2)}`);
  };
  const checkActions = async () => {
    const { theme, size, trigger, send, bar } = await page.evaluate(() => {
      const box = selector => document.querySelector(`.home-composer ${selector}`).getBoundingClientRect().toJSON();
      return { theme: window.test.theme(), size: [innerWidth,innerHeight], trigger: box('.sdb-trigger, .sdb-active-strip'),
        send: box('.composer-btn.send'), bar: box('.composer-bar') };
    });
    const context = `${theme} ${size.join('x')} ${JSON.stringify({ trigger, send, bar })}`;
    assert.ok(trigger.width >= 28 && trigger.left >= bar.left-1 && trigger.right <= send.left, context);
    assert.ok(send.right <= bar.right+1 && send.bottom <= size[1] && send.width > 0, context);
    assert.ok(Math.abs(trigger.top+trigger.height/2 - send.top-send.height/2) < 1, context);
  };
  await page.goto(`${server.resolvedUrls.local[0]}${name}.html`, {waitUntil:'domcontentloaded', timeout:90000});
  await input.waitFor();
  const {themes, ids} = await page.evaluate(() => ({themes:window.test.themes,ids:window.test.ids}));
  assert.deepEqual(ids.sort(), themes.sort());
  assert.equal(await picker.count(),3);
  await theme('ink-dark');
  const atlas = page.locator('.sky-backdrop[data-atlas]');
  const observe = page.locator('.atlas-toggle');
  await atlas.waitFor();
  // 同一幅星图在两个确定的时刻重绘。校验位图亮点、悬停位置和星座连线共用一帧。
  const skyAt = async time => {
    await page.evaluate(time => {
      window.test.realNow ??= Date.now;
      Date.now = () => time;
      document.dispatchEvent(new Event('visibilitychange'));
    }, time);
    await page.waitForFunction(time => window.test.visibleSky()?.time === time, time);
    return page.evaluate(() => {
      const frame = window.test.visibleSky();
      const {x, y, figure} = frame.stars.find(s => s.name === '天枢');
      const canvas = document.querySelector('.sky-backdrop');
      const pixel = canvas.getContext('2d').getImageData(x, y, 1, 1).data;
      return { x, y, path:figure.path, light:Math.max(...pixel.slice(0,3)), center:frame.centerHours };
    });
  };
  const skyStart = Date.UTC(2026,11,16,11,25);
  const firstFrame = await skyAt(skyStart);
  await shot('ink-dark-home');
  await input.fill('保留未发送的草稿');
  await observe.click();
  await input.waitFor({state:'hidden'});
  const verifyStar = async frame => {
    assert.ok(frame.light > 150, '天枢应落在亮星上');
    await page.mouse.move(frame.x, frame.y);
    const label = page.locator('.atlas-caption');
    await label.waitFor();
    assert.match(await label.innerText(),/天枢.*北斗七星.*视星等/s);
    assert.equal(await page.locator('.atlas-outline path').getAttribute('d'), frame.path);
  };
  await verifyStar(firstFrame);
  await shot('ink-dark-map');
  // 牛郎星与河鼓增八在这个视场中相隔不足 5px，精确落在星心时都能被单独选中。
  for (const name of ['牛郎星', '河鼓增八']) {
    const {x,y} = await page.evaluate(name => window.test.visibleSky().stars.find(s => s.name === name), name);
    await page.mouse.move(x,y);
    await page.waitForFunction(name => document.querySelector('.atlas-caption span')?.textContent === name, name);
  }
  const laterFrame = await skyAt(skyStart + 12 * 3600000);
  assert.ok(Math.abs((laterFrame.center - firstFrame.center + 24) % 24 - 12.033) < .001);
  assert.ok(Math.abs(laterFrame.x - firstFrame.x) > 300);
  assert.notEqual(firstFrame.path,laterFrame.path);
  await verifyStar(laterFrame);
  await page.keyboard.press('Escape');
  await input.waitFor();
  assert.equal(await input.inputValue(), '保留未发送的草稿');
  await input.fill('');
  await page.evaluate(() => {
    Date.now = window.test.realNow;
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await page.emulateMedia({reducedMotion:'reduce'});
  assert.equal(await page.locator('.atlas-pole').evaluate(el=>el.getAnimations().length), 0);
  for (const [width,height] of [[1280,720],[945,591],[640,470],[1440,900]]) {
    await page.setViewportSize({width,height});
    await page.waitForFunction(() => {
      const canvas = document.querySelector('.sky-backdrop');
      if (canvas.width !== innerWidth || canvas.height !== innerHeight) return false;
      const button = document.querySelector('.atlas-toggle').getBoundingClientRect();
      const picker = document.querySelector('.home-theme-picker').getBoundingClientRect();
      const input = document.querySelector('.home-composer').getBoundingClientRect();
      return button.right < picker.left && Math.max(button.bottom,picker.bottom) < input.top;
    });
    await checkActions();
  }
  await page.emulateMedia({reducedMotion:'no-preference'});
  await page.evaluate(()=>window.test.setHome(false));
  await atlas.waitFor({state:'detached'});
  await page.waitForFunction(()=>!window.test.visibleSky());
  assert.equal(await observe.count(),0);
  await page.evaluate(()=>window.test.setHome(true));
  await atlas.waitFor();
  await picker.first().click();
  await theme('ink-light');
  assert.equal(await observe.count(),0);
  await gallery();
  assert.equal(await page.locator('.theme-series-card').count(),7);
  assert.equal(await card('natsume').count(),0);
  assert.equal(await page.locator('.settings-modal .home-theme-picker').count(),0);
  assert.equal(art.size,0,'Other themes should not load Steins artwork');
  await shot('gallery');
  assert.equal(fateArt.size,0,'No Fate artwork before selecting the series');
  await card('fate').click();
  await theme('fate-saber');
  await dismiss();
  const painting = page.locator('.fate-art');
  await painting.waitFor();
  await painting.evaluate(el=>el.decode());
  assert.equal(fateArt.size,1,'Only decode the selected chapter');
  const scene = () => page.locator('.fate-home').getAttribute('data-scene');
  const first = await scene();
  assert.equal(await page.locator('.fate-poem :is(nav,button,[role="button"])').count(),0);
  await page.locator('.sidebar-rail [aria-label="新建会话"]').click();
  await page.waitForFunction(first => {
    const next = document.querySelector('.fate-home')?.dataset.scene;
    return next && next !== first;
  }, first);
  const drawn = await scene();
  const fateBox = () => page.evaluate(() => {
    const snap = s => {
      const r = document.querySelector(s).getBoundingClientRect();
      return { x: Math.round(r.x * 10) / 10, y: Math.round(r.y * 10) / 10, w: Math.round(r.width * 10) / 10, h: Math.round(r.height * 10) / 10 };
    };
    return { home: snap('.fate-home'), art: snap('.fate-art'), poem: snap('.fate-poem'), input: snap('.home-composer .composer-input') };
  });
  const beforeInput = await fateBox();
  await input.fill('留在这一幕');
  await page.waitForTimeout(30);
  const afterSingleLine = await fateBox();
  assert.deepEqual(afterSingleLine.input.h, beforeInput.input.h, 'typing a single line keeps Fate home input height unchanged');
  assert.deepEqual(afterSingleLine.home, beforeInput.home, 'typing single line causes 0px shift on .fate-home');
  assert.deepEqual(afterSingleLine.art, beforeInput.art, 'typing single line causes 0px shrink/shift on .fate-art');
  assert.deepEqual(afterSingleLine.poem, beforeInput.poem, 'typing single line causes 0px shift on .fate-poem');
  await input.fill('第一行\n第二行\n第三行\n第四行\n第五行\n第六行');
  await page.waitForTimeout(30);
  const afterMultiLine = await fateBox();
  assert.ok(afterMultiLine.input.h > beforeInput.input.h + 20, `multi-line input should still expand (${beforeInput.input.h} -> ${afterMultiLine.input.h})`);
  assert.deepEqual(afterMultiLine.home, beforeInput.home, 'multi-line input expansion causes 0px shrink/shift on .fate-home');
  assert.deepEqual(afterMultiLine.art, beforeInput.art, 'multi-line input expansion causes 0px shrink/shift on .fate-art');
  assert.deepEqual(afterMultiLine.poem, beforeInput.poem, 'multi-line input expansion causes 0px shift on .fate-poem');
  await input.fill('');
  await page.waitForTimeout(30);
  assert.deepEqual((await fateBox()).input.h, beforeInput.input.h, 'clearing input restores exact initial height');
  assert.equal(await scene(),drawn);
  // Cover all five compositions without relying on the random draw to find Avalon.
  for (const [index, key] of ['caliburn','camelot','camlann','excalibur','avalon'].entries()) {
    await page.evaluate(i => window.test.setState(s => { s.fateChapter = i; }), index);
    await page.locator('.fate-home[data-scene="'+key+'"]').waitFor();
    await painting.evaluate(el=>el.decode());
    await checkActions();
    await shot('saber-'+key);
  }
  assert.equal(fateArt.size,5);
  await page.locator('.fate-expand').click();
  await page.locator('.fate-gallery').waitFor();
  await page.keyboard.press('Escape');
  await input.waitFor();
  assert.equal(await picker.count(), 7);
  assert.equal(await page.locator('.home-theme-picker [data-choice^="fate-jeanne"]').count(), 1);
  // Both outcomes are persistent themes. Only an actual duel needs the cels.
  {
    const duel = page.locator('.jeanne-battle');
    const sun = page.getByRole('button',{name:'贞德 · 亮色',exact:true});
    const moon = page.getByRole('button',{name:'黑贞德 · 暗色',exact:true});
    const homeText = ['.jeanne-menu summary', '.home-composer .pill', '.home-composer .composer-input'];
    const chatText = ['.fate-banner small', '.fate-banner strong', '.ht-user-bubble', '.ht-assistant', '.chat-foot .composer-input'];
    const checkPhase = async (id, mode) => {
      await theme(id);
      await painting.evaluate(el=>el.decode());
      assert.equal(await page.evaluate(()=>getComputedStyle(document.documentElement).colorScheme),mode);
      assert.equal(await page.evaluate(()=>localStorage.getItem('fd:theme')),id);
      assert.equal(await (mode==='light'?sun:moon).getAttribute('aria-pressed'),'true');
      assert.equal(await page.locator('.jeanne-menu summary').innerText(), 'Ruler/Avenger');
      assert.equal(await page.locator('.jeanne-switch button[aria-pressed="true"]').count(), 1);
    };
    await input.fill('双旗之下');
    const choice = page.getByRole('button',{name:'Ruler/Avenger',exact:true});
    await choice.click();
    await checkPhase('fate-jeanne','light');
    await checkContrast(homeText);
    assert.ok(!fateArt.has('night.webp') && !fateArt.has('ruler.webp') && !fateArt.has('avenger.webp'));
    await shot('jeanne-light');
    await moon.click();
    await checkPhase('fate-jeanne-alter','dark');
    await checkJeanneBattle(page, 'avenger');
    assert.ok(!fateArt.has('ruler.webp'));
    await page.keyboard.press('Escape');
    await duel.waitFor({state:'hidden'});
    assert.equal(await input.inputValue(),'双旗之下');
    await input.fill('');
    await shot('jeanne-dark');
    await checkContrast(homeText);
    await page.evaluate(()=>window.test.setHome(false));
    await page.locator('.fate-banner strong').waitFor();
    await checkContrast(chatText);
    await page.evaluate(()=>window.test.setHome(true));
    await moon.waitFor();
    await page.locator('.jeanne-menu summary').click();
    assert.equal(await choice.getAttribute('aria-pressed'), 'true');
    await choice.click();
    assert.ok(await duel.isHidden());
    await checkPhase('fate-jeanne-alter','dark');
    await page.locator('.jeanne-menu summary').click();
    await page.getByRole('button',{name:'Saber · 遥远的理想乡'}).click();
    await theme('fate-saber');
    await choice.click();
    await checkPhase('fate-jeanne-alter','dark');
    assert.ok(await duel.isHidden());
    await page.emulateMedia({reducedMotion:'reduce'});
    await page.locator('.fate-home[data-motion="off"]').waitFor();
    await sun.click();
    await checkPhase('fate-jeanne','light');
    assert.ok(await duel.isHidden() && !fateArt.has('ruler.webp'));
    await page.emulateMedia({reducedMotion:'no-preference'});
    await page.locator('.fate-home[data-motion="on"]').waitFor();
    await moon.click();
    await duel.click();
    await sun.click();
    await checkJeanneBattle(page, 'ruler');
    await duel.waitFor({state:'hidden'});
    assert.equal(await duel.locator('img').getAttribute('src'),null);
    assert.equal(await duel.evaluate(el=>el.getAnimations({subtree:true}).length),0);
    assert.equal(await duel.locator('canvas').evaluate(el=>el.width),0);
    await page.evaluate(()=>window.test.setHome(false));
    await page.getByText('Ruler  ⁄  贞德').waitFor();
    await checkContrast(chatText);
    await page.evaluate(()=>window.test.setHome(true));
    await sun.waitFor();
    assert.ok(await duel.isHidden());
    await page.locator('.jeanne-menu summary').click();
  }
  await page.getByRole('button', {name: 'Archer · 无限剑制'}).click();
  await theme('fate-archer');
  await page.locator('.fate-cloth:not([hidden])').waitFor();
  assert.equal(await page.locator('.fate-cloth canvas').count(),2);
  assert.match(await page.locator('.fate-verse').innerText(),/喂，前方可是地狱啊/);
  const fateMotion = page.locator('.fate-motion');
  assert.equal(await fateMotion.innerText(),'✧ 特效开');
  assert.equal(await fateMotion.getAttribute('aria-pressed'),'true');
  await input.click();
  await page.keyboard.type('无限剑制');
  const transformAtInput = await page.locator('.fate-film').evaluate(el=>el.style.transform);
  await page.waitForFunction(prev=>{
    const el = document.querySelector('.fate-film');
    return Boolean(el && el.style.transform && el.style.transform !== prev);
  }, transformAtInput, { timeout: 600 });
  await input.fill('');
  await fateMotion.click();
  assert.equal(await fateMotion.innerText(),'✧ 特效关');
  assert.equal(await fateMotion.getAttribute('aria-pressed'),'false');
  await page.locator('.fate-cloth[hidden]').waitFor({state:'attached'});
  await fateMotion.click();
  assert.equal(await fateMotion.innerText(),'✧ 特效开');
  assert.equal(await fateMotion.getAttribute('aria-pressed'),'true');
  await page.locator('.fate-cloth:not([hidden])').waitFor();
  await checkContrast(['.composer-bar .pill','.composer-input','.fate-controls>button']);
  await shot('archer');
  for (const [width,height] of [[960,600],[640,470],[1440,900]]) {
    await page.setViewportSize({width,height});
    await checkActions();
    await shot('archer-'+width);
  }
  await page.emulateMedia({reducedMotion:'reduce'});
  await page.locator('.fate-cloth[hidden]').waitFor({state:'attached'});
  await page.emulateMedia({reducedMotion:'no-preference'});
  await page.locator('.fate-cloth:not([hidden])').waitFor();
  await page.evaluate(()=>window.test.setHome(false));
  await page.locator('.fate-banner').waitFor();
  assert.equal(await page.locator('.fate-banner .fate-motion').innerText(),'✧ 特效开');
  assert.equal(await page.locator('.fate-cloth').count(),0);
  await shot('archer-chat');
  await page.evaluate(()=>window.test.setHome(true));
  for (const [key, role, name, verse] of [
    ['gilgamesh', 'Archer', '吉尔伽美什', '谁来承认谁来允许又有谁来背负罪恶王来承认王来允许王来背负整个世界'],
    ['assassin', 'Assassin', '佐佐木小次郎', '一念通神燕返「没什么了不起的。只是一时兴起，想斩下飞燕罢了。」'],
  ]) {
    assert.ok(!fateArt.has(key + '.webp'), 'Fixed scenes must load on demand');
    const patch = key === 'gilgamesh' ? 'eyelids.webp' : 'gate.webp';
    assert.ok(!fateArt.has(patch), 'Only fetch the selected portrait layers');
    await input.fill('保留草稿');
    const choice = page.getByRole('button', { name: role + ' · ' + name });
    await choice.click();
    await theme('fate-' + key);
    await page.locator('.fate-home[data-scene="' + key + '"]').waitFor();
    await painting.evaluate(el => el.decode());
    assert.ok(fateArt.has(key + '.webp'));
    assert.equal(await choice.getAttribute('aria-pressed'), 'true');
    assert.equal(await page.locator('.fate-poem h1').innerText(), role);
    assert.equal((await page.locator('.fate-verse').innerText()).replace(/\s/g, ''), verse);
    assert.equal(await page.locator('.fate-cloth canvas').count(), 0);
    assert.equal(await input.inputValue(), '保留草稿');
    await input.fill('');
    const effects = enabled => page.waitForFunction(on => {
      const el = document.querySelector('.fate-weather');
      const layers = document.querySelectorAll('.fate-portrait');
      return el && (on ? el.width > 0 && el.height > 0 && layers.length === 1
        : el.width === 0 && el.height === 0 && layers.length === 0);
    }, enabled);
    await effects(true);
    assert.ok(fateArt.has(patch));
    await shot(key);
    // Sample the breastplate / ponytail independently of the ambient particles.
    const body = page.locator('.fate-portrait');
    const [x,y] = key === 'gilgamesh' ? [1150,505] : [1520,352];
    const sample = await page.waitForFunction(([x,y]) => {
      const data = document.querySelector('.fate-portrait').getContext('2d').getImageData(x,y,16,16).data;
      return data.some(Boolean) && data;
    }, [x,y]);
    await page.waitForFunction(({x,y,sample}) => {
      const data = document.querySelector('.fate-portrait').getContext('2d').getImageData(x,y,16,16).data;
      return data.some((value,i) => value !== sample[i]);
    }, {x,y,sample});
    await sample.dispose();
    if (key === 'assassin') {
      // Sample the real blade and the leaf layer at fixed times, independently of RAF speed.
      const cuts = await painting.evaluate(async art => {
        const { createLeaves, windTime } = await import('/src/components/fate/leaves.ts');
        const leaves = await createLeaves();
        const canvas = document.createElement('canvas');
        canvas.width = art.naturalWidth;
        canvas.height = art.naturalHeight;
        const ctx = canvas.getContext('2d', { willReadFrequently:true });
        ctx.drawImage(art,0,0);
        // The bright upper contour bows upwards between the tip and the grip.
        const band = ctx.getImageData(0,555,canvas.width,60).data;
        const rim = x => {
          for (let row = 0; row < 60; row++) {
            // Exclude the pink blossoms above the right end of the highlight.
            if (band[4 * (row * canvas.width + x)] > 205) return 555 + row;
          }
          return NaN;
        };
        const up = rim(320) > rim(742) + 20 && rim(940) > rim(742) + 5;
        const frame = t => {
          ctx.clearRect(0,0,canvas.width,canvas.height);
          leaves(ctx,t,windTime(t));
        };
        const ink = (x,y,w,h) => ctx.getImageData(x,y,w,h).data.some((v,i) => i%4 === 3 && v > 170);
        const samples = Array.from({length: 9}, (_,round) => {
          if (round === 6) {
            // Match the narrow portrait crop, which hides the first 510 artwork pixels.
            canvas.style.cssText = 'position:fixed;visibility:hidden;width:850px;height:941px;object-fit:cover;object-position:62% 0%';
            document.body.append(canvas);
          }
          const t = 8 * round;
          // Locate the foreground leaf just before contact, excluding faint distant leaves.
          frame(t + 4.59);
          const {data: pixels, width} = ctx.getImageData(305,530,665,80);
          let left = width, right = 0, bottom = 0;
          for (let i = 3; i < pixels.length; i += 4) {
            if (pixels[i] <= 230) continue;
            const col = (i >> 2) % width;
            left = Math.min(left, col);
            right = Math.max(right, col);
            bottom = Math.floor(i / (4 * width)) + 530;
          }
          const x = 305 + Math.round((left + right) / 2), y = rim(x);
          const touch = Math.abs(bottom - y) <= 4;
          frame(t + 4.5);
          const above = ink(x-19,y-33,38,21) && !ink(x-3,y-4,6,7);
          frame(t + 4.72);
          const glint = ctx.getImageData(x-3,y-1,7,5).data.some((v,i,data) =>
            i%4 === 2 && v > 200 && data[i+1] > 150);
          frame(t + 5.55);
          const split = ink(x-100,y+40,95,100) && ink(x+5,y+40,95,100) && !ink(x-3,y+40,6,100);
          return { x, y, up, touch, above, glint, split, still: windTime(t+4.25) === windTime(t+4.6) };
        });
        canvas.remove();
        return samples;
      });
      for (const [i, cut] of cuts.entries()) {
        assert.ok(cut.up && cut.touch && cut.above && cut.glint && cut.split && cut.still, JSON.stringify(cut));
        // The foreground leaf's pixel bounds can be a few pixels off its center.
        assert.ok(cut.x <= 704, 'Keep the grip end clear in both wide and narrow layouts');
        if (i && i !== 6) assert.ok(Math.abs(cut.x - cuts[i-1].x) > (i < 6 ? 40 : 15), 'Consecutive contacts should be visibly distinct');
      }
      for (let i = 0; i < 6; i += 3) {
        const [tip, front, middle] = cuts.slice(i, i+3).map(c => c.x).sort((a,b) => a-b);
        assert.ok(tip < 450 && front > 480 && front < 580 && middle > 610,
          'Spread contacts between the tip and the middle: ' + [tip, front, middle]);
      }
      assert.ok(cuts.slice(6).every(c => c.x > 540), 'Keep contacts visible in a narrow window');
    }
    await checkContrast(['.composer-bar .pill','.composer-input','.fate-controls>button']);
    await fateMotion.click();
    await effects(false);
    // Inspect the portrait layer right as it joins the DOM: must be CPU-backed, already painted, and without dual-mask intersect.
    await page.evaluate(([x, y]) => {
      const film = document.querySelector('.fate-film');
      window.portraitCheck = null;
      const observer = new MutationObserver(() => {
        const layer = film.querySelector('.fate-portrait');
        if (!layer) return;
        observer.disconnect();
        const ctx = layer.getContext('2d');
        const cs = getComputedStyle(layer);
        window.portraitCheck = {
          willReadFrequently: !!ctx.getContextAttributes?.().willReadFrequently,
          paintedOnAttach: ctx.getImageData(x, y, 16, 16).data.some(Boolean),
          maskComposite: cs.maskComposite || cs.webkitMaskComposite || '',
        };
      });
      observer.observe(film, { childList: true });
    }, [x, y]);
    await fateMotion.click();
    await effects(true);
    const portraitCheck = await page.evaluate(() => {
      const weather = document.querySelector('.fate-weather');
      const wCtx = weather?.getContext('2d');
      const wCs = weather ? getComputedStyle(weather) : null;
      return {
        ...window.portraitCheck,
        weatherCpu: !!wCtx?.getContextAttributes?.().willReadFrequently,
        weatherMask: wCs?.maskImage || wCs?.webkitMaskImage || '',
      };
    });
    assert.equal(portraitCheck?.willReadFrequently, true, key + ' portrait canvas must stay CPU-backed (willReadFrequently)');
    assert.equal(portraitCheck?.paintedOnAttach, true, key + ' must attach a painted frame');
    assert.ok(!/intersect/i.test(portraitCheck?.maskComposite ?? ''), key + ' portrait canvas must not trigger mask-composite: intersect');
    assert.equal(portraitCheck?.weatherCpu, true, key + ' weather canvas must stay CPU-backed (willReadFrequently)');
    assert.equal(portraitCheck?.weatherMask, 'none', key + ' weather canvas must not trigger a CSS mask RenderPass');
    await page.emulateMedia({reducedMotion:'reduce'});
    await effects(false);
    assert.equal(await page.locator('.fate-poem h1').evaluate(el=>el.getAnimations().length), 0);
    await page.emulateMedia({reducedMotion:'no-preference'});
    await effects(true);
    for (const [width,height] of [[960,600],[640,470],[800,950],[1440,900]]) {
      await page.setViewportSize({width,height});
      await checkActions();
      assert.deepEqual(await body.boundingBox(), await painting.boundingBox(), 'Portrait follows the painting crop');
      const fit = await page.evaluate(() => {
        const home = document.querySelector('.home').getBoundingClientRect();
        return [...document.querySelectorAll('.fate-controls button, .fate-verse p')].every(el => {
          const r = el.getBoundingClientRect();
          return r.left >= home.left && r.right <= home.right + 1 && r.width > 0 && r.bottom <= home.bottom;
        });
      });
      assert.ok(fit, key + ' controls and text at ' + width);
      if (width !== 1440) await shot(key + '-' + width);
    }
    await page.locator('.fate-expand').click();
    await page.locator('.fate-gallery').waitFor();
    await effects(false);
    await page.keyboard.press('Escape');
    await input.waitFor();
    await effects(true);
    await page.evaluate(()=>window.test.setHome(false));
    await page.locator('.fate-banner').waitFor();
    assert.equal(await body.count(),0);
    assert.equal(await page.locator('.fate-banner canvas').evaluate(el => !!el.getContext('2d')?.getContextAttributes?.().willReadFrequently), true, key + ' banner canvas must stay CPU-backed');
    assert.equal(await page.locator('.fate-banner small').textContent(), role + '  ⁄  ' + name);
    assert.ok(await page.locator('.fate-banner').evaluate((el,k) => el.style.backgroundImage.includes(k + '.webp'), key));
    await shot(key+'-chat');
    assert.equal(await page.evaluate(expected => {
      window.test.setHome(true);
      return document.querySelector('.fate-home')?.dataset.scene === expected;
    }, key), true, key + ' FateHome must mount synchronously when opening a new session');
  }
  await page.reload({waitUntil:'domcontentloaded'});
  await theme('fate-assassin');
  await page.locator('.fate-home[data-scene="assassin"]').waitFor();
  assert.ok(!fateArt.has('lancer.webp'), 'Load the spear scene on demand');
  assert.ok(!fateArt.has('lancer-gaze.webp'), 'Load the close-up only in the animated scene');
  await input.fill('保留草稿');
  await Promise.all([
    page.waitForRequest('**/lancer-gaze.webp'),
    page.getByRole('button', {name:'Lancer · 库丘林'}).click(),
  ]);
  await theme('fate-lancer');
  await painting.evaluate(el => el.decode());
  assert.equal(await scene(), 'lancer');
  assert.equal(await input.inputValue(), '保留草稿');
  await input.fill('');
  assert.match(await page.locator('.fate-verse').textContent(), /刺穿死棘之枪Gáe Bolg/);
  assert.equal(await page.locator('.fate-verse p').last().textContent(),
    '这种事我已经习惯了。\n因为所谓的英雄啊，\n总是会死在不合情理的命令之下。');
  const charge = on => page.waitForFunction(enabled => {
    const layer = document.querySelector('.fate-weather');
    const transform = document.querySelector('.fate-film')?.style.transform;
    return layer && transform === '' && (enabled ? layer.width > 0 && layer.height > 0
      : layer.width === 0 && layer.height === 0);
  }, on);
  await charge(true);
  await checkContrast(['.composer-bar .pill','.composer-input','.fate-controls>button']);
  await shot('lancer');
  // Queue a burst before the worker can reply. Only the first and last
  // samples should arrive, at the requested DPR, with no stale insert.
  const delivery = await page.evaluate(async () => {
    const {lancerHome} = await import('/src/components/fate/lancerHome.ts');
    const canvas = document.createElement('canvas');
    canvas.width = 2006;
    canvas.height = 1129;
    const ctx = canvas.getContext('2d',{willReadFrequently:true});
    ctx.scale(1.5,1.5);
    const plane = {x:0,y:0,w:1338,h:753,scale:.8};
    const owner = new AbortController();
    const draw = await lancerHome(ctx,plane,true,owner.signal);
    const frames = [];
    const blit = ctx.drawImage.bind(ctx);
    const ready = new Promise(resolve => {
      ctx.drawImage = (bitmap,...args) => {
        blit(bitmap,...args);
        if (!(bitmap instanceof ImageBitmap)) return;
        const red = (x,y) => {
          const [r,,,a] = ctx.getImageData(Math.round(x*1.2),Math.round(y*1.2),1,1).data;
          return r*a/255;
        };
        frames.push([red(640,402),red(218,873)]);
        if (frames.length === 2) resolve();
      };
    });
    draw(1.61);
    draw(2.4);
    draw(3.84);
    try {
      await Promise.race([ready,new Promise((_,reject) =>
        setTimeout(() => reject(new Error('No Lancer worker frames')),5000))]);
    } finally {
      owner.abort();
    }
    return frames;
  });
  assert.ok(delivery[0][0] > 125 && delivery[1][0] < 50 && delivery[1][1] > 110,
    'Worker should deliver the eye insert and latest charged point: ' + JSON.stringify(delivery));
  // Check each shot against the same point in the following idle cycle.
  const light = await page.evaluate(async () => {
    const {renderSurge} = await import('/src/components/fate/lancer.ts');
    const {loadGaze} = await import('/src/components/fate/lancerHome.ts');
    const canvas = document.createElement('canvas');
    canvas.width = 1672;
    canvas.height = 941;
    const ctx = canvas.getContext('2d',{willReadFrequently:true});
    const plane = {x:0,y:0,w:1672,h:941,scale:1};
    const intro = renderSurge(ctx, plane, await loadGaze(true));
    const idle = renderSurge(ctx, plane, await loadGaze(false));
    const sample = (draw,t,x,y) => {
      ctx.clearRect(0,0,1672,941);
      draw(t);
      const [r,,,a] = ctx.getImageData(x,y,1,1).data;
      return r * a / 255;
    };
    // Points just outside either edge of the blade, shaft and rear grip.
    const probes = [[525,678],[577,786],[895,526],[926,589],[1321,327],[1346,377],[1582,200],[1606,251]];
    // Sample the two sides of the blade at equal offsets from its centre.
    // Pink is the bright core, crimson the outer folds. Ignore the blue rain.
    const colours = (x,y) => {
      const block = ctx.getImageData(x-32,y-32,64,64).data;
      let pink = 0, crimson = 0, orange = 0;
      for (let i=0;i<block.length;i+=4) {
        if (block[i]*block[i+3] < 125*255) continue;
        const g = block[i+1], b = block[i+2];
        if (b > g+40 && b >= 75) pink++;
        if (g < 30 && b < 75) crimson++;
        if (g > b+10) orange++;
      }
      return {pink,crimson,orange};
    };
    const charged = [];
    const aura = [0,2.4,3.5,4.06,6.8,8.4].map(t => {
      ctx.clearRect(0,0,1672,941);
      idle(t);
      if (t >= 3.5 && t <= 4.1) {
        charged.push({
          core: colours(525,678),
          upper: colours(552,621),
          lower: colours(639,800),
          rear: colours(1321,327),
        });
      }
      return probes.map(([x,y]) => {
        const block = ctx.getImageData(x-8,y-8,16,16).data;
        let sum = 0;
        for (let i=0;i<block.length;i+=4) sum += block[i] * block[i+3];
        return Math.round(sum / (256 * 255));
      });
    });
    return {
      aura, charged,
      iris: sample(intro,1.61,640,402),
      repeat: sample(intro,10.01,640,402),
      resume: sample(idle,1.61,640,402),
      rest: sample(intro,0,218,873),
      tip: sample(intro,3.84,218,873),
      sky: sample(intro,3.84,240,150),
    };
  });
  assert.ok(light.iris > 125 && light.repeat < 50 && light.resume < 50, 'One close-up: ' + JSON.stringify(light));
  assert.ok(light.tip > light.rest + 60 && light.sky < 50, 'Localised spear light: ' + JSON.stringify(light));
  assert.ok(light.aura.flat().every(level => level > 15), 'Continuous aura: ' + JSON.stringify(light.aura));
  for (const {core,upper,lower,rear} of light.charged) {
    assert.ok(core.pink > rear.pink + 1000, 'The pink core should gather ahead of the hand');
    assert.ok(upper.crimson > 300 && lower.crimson > 300, 'Crimson aura on both sides of the blade');
    assert.ok(core.orange + upper.orange + lower.orange < 50, 'No orange fire on the spear');
  }
  assert.ok(Math.abs(light.charged[0].lower.crimson - light.charged[1].lower.crimson) > 200,
    'The outer folds must move independently of the tip flare');
  assert.ok(light.aura[2].some((level,i) => Math.abs(level - light.aura[3][i]) > 20),
    'The aura must move while the rain and charge level are held');
  for (const [width,height] of [[425,710],[640,470],[800,950],[1060,930],[1440,900]]) {
    await page.setViewportSize({width,height});
    await checkActions();
    assert.ok(await page.locator('.fate-verse p').last().evaluate(el => {
      const text = el.getBoundingClientRect();
      const dock = document.querySelector('.home-composer').getBoundingClientRect();
      return text.left >= 0 && text.right <= innerWidth && text.bottom < dock.top;
    }), 'Lancer quote above the composer at ' + width);
    assert.ok(await painting.evaluate(el => {
      const frame = el.getBoundingClientRect();
      const dock = document.querySelector('.home-composer').getBoundingClientRect();
      const tipX = frame.left + frame.width * 218/1672;
      const tipY = frame.top + frame.height * 894/941;
      return tipX > 0 && tipX < innerWidth && tipY < dock.top;
    }), 'Gáe Bolg point above the composer at ' + width);
  }
  await fateMotion.click();
  await charge(false);
  await fateMotion.click();
  await charge(true);
  await page.locator('.fate-expand').click();
  await charge(false);
  await page.keyboard.press('Escape');
  await charge(true);
  await page.emulateMedia({reducedMotion:'reduce'});
  await charge(false);
  await page.emulateMedia({reducedMotion:'no-preference'});
  await charge(true);
  await page.evaluate(()=>window.test.setHome(false));
  await page.getByText('Lancer  ⁄  库丘林').waitFor();
  await shot('lancer-chat');
  await page.reload({waitUntil:'domcontentloaded'});
  await theme('fate-lancer');
  await charge(true);
  assert.ok(!fateArt.has('killer.webp'), 'Other Fate themes do not load the comic');
  await input.fill('保留草稿');
  await page.getByRole('button', {name:'Master · 卫宫切嗣'}).click();
  await theme('fate-kiritsugu');
  await page.locator('.kiri-ready').waitFor();
  const play = page.locator('.kiri-play'), seek = page.locator('.kiri-seek');
  const playing = () => page.waitForFunction(() => document.querySelector('.kiri-seek')?.valueAsNumber > 0);
  await playing();
  assert.equal(await input.inputValue(), '保留草稿');
  assert.ok(fateArt.has('killer.webp') && !fateArt.has('geas.webp'));
  const reel = await page.locator('.kiri-film canvas').elementHandle();
  assert.equal(await reel.evaluate(c=>c.getContext('2d').getContextAttributes().willReadFrequently), true);
  await play.click();
  const jump = async t => seek.evaluate((el,t) => {
    el.valueAsNumber=t;
    el.dispatchEvent(new Event('input',{bubbles:true}));
  },t);
  await jump(13.8);
  await page.locator('.kiri-acts button[title="固有时制御"][aria-pressed="true"]').waitFor();
  await page.waitForFunction(()=>performance.getEntriesByType('resource').some(r=>r.name.endsWith('/castle.webp')));
  await page.waitForTimeout(180);
  assert.equal(await seek.inputValue(),'13.8');
  assert.equal(await page.evaluate(()=>getComputedStyle(document.documentElement).colorScheme),'dark');
  await checkContrast(['.kiri-acts button[aria-pressed="true"]','.kiri-acts button[aria-pressed="false"] small',
    '.kiri-reader','.composer-input','.fate-history']);
  const beforeResize = page.viewportSize();
  for (const [width,height] of [[1440,900],[880,640],[640,470],[390,844],[340,710]]) {
    await page.setViewportSize({width,height});
    await page.evaluate(()=>document.fonts.ready);
    const fit = await page.evaluate(()=>{
      const rect = sel => document.querySelector(sel).getBoundingClientRect();
      const film=rect('.kiri-film'), bar=rect('.kiri-bar'), chapters=rect('.kiri-acts');
      const top=rect('.fate-controls'), composer=rect('.home-composer');
      return {
        width: film.width, height:film.height,
        side: chapters.left>=film.right-1,
        fits: top.bottom<=film.top+1 && film.bottom<=bar.top+1 && bar.bottom<=composer.top+1 &&
          chapters.bottom<=composer.top+1 && top.right<=innerWidth &&
          [...document.querySelectorAll('.kiri button,.fate-controls button')].every(el=>{
            const box=el.getBoundingClientRect();
            return box.width>0 && box.right<=innerWidth+1 && box.left>=0;
          })
      };
    });
    assert.ok(fit.fits && fit.width>120, 'Kiritsugu controls fit at '+width+'px');
    assert.ok(Math.abs(fit.width-fit.height*16/9)<1,'Preserve the whole frame');
    if (width===1440 || width===390) assert.equal(fit.side,width===1440);
  }
  await page.setViewportSize(beforeResize);
  await page.locator('.fate-expand').click();
  await page.locator('.fate-gallery .kiri-acts button').last().waitFor();
  await page.keyboard.press('Escape');
  await input.waitFor();
  assert.equal(await input.inputValue(),'保留草稿');
  assert.equal(await seek.inputValue(),'13.8');
  await shot('kiritsugu-castle');
  const readComic = page.locator('.kiri-reader');
  await readComic.click();
  const panels = page.locator('.kiri-page .frame');
  await panels.first().waitFor();
  assert.equal(await panels.count(),4);
  await panels.first().click();
  await page.locator('.kiri-page .zoomed').waitFor();
  await readComic.click();
  assert.ok(!fateArt.has('moon.webp') && !fateArt.has('promise.webp'), 'Moonlight is opt-in');
  // The slider may be clamped to its new range before the two image requests start.
  await Promise.all([
    page.waitForRequest('**/kiritsugu/moon.webp'),
    page.waitForRequest('**/kiritsugu/promise.webp'),
    page.locator('.kiri-tools button[title="月下的约定"]').click(),
  ]);
  await page.waitForFunction(()=>{
    const el=document.querySelector('.kiri-seek');
    return +el.max < 13 && el.valueAsNumber > 0 && el.valueAsNumber < 12;
  });
  assert.ok(fateArt.has('moon.webp') && fateArt.has('promise.webp'));
  await shot('kiritsugu-moon');
  await page.locator('.kiri-tools button[title="返回正文"]').click();
  await page.waitForFunction(()=>document.querySelector('.kiri-seek').value==='13.8');
  assert.equal(await play.getAttribute('aria-label'),'继续播放');
  await page.emulateMedia({reducedMotion:'reduce'});
  await page.waitForSelector('.kiri-play:disabled');
  await page.emulateMedia({reducedMotion:'no-preference'});
  await page.waitForFunction(()=>document.querySelector('.kiri-seek').valueAsNumber > 13.8);
  await page.evaluate(()=>window.test.setHome(false));
  await page.getByText('Master  ⁄  卫宫切嗣').waitFor();
  await checkContrast(['.fate-banner strong','.ht-user-bubble','.ht-assistant','.chat-foot .composer-input']);
  await shot('kiritsugu-chat');
  await page.waitForFunction(c=>!c.isConnected && c.width===0 && c.height===0, reel);
  await page.reload({waitUntil:'domcontentloaded'});
  await theme('fate-kiritsugu');
  await page.locator('.kiri-ready').waitFor();
  await playing();
  await page.evaluate(()=>window.test.setState(s => { s.fateChapter=4; }));
  await picker.first().click();
  await theme('fate-saber');
  await page.locator('.fate-home[data-scene="avalon"]').waitFor();
  await page.evaluate(()=>window.test.setState(s=>{s.currentId='__pending__example'}));
  await page.getByText('Saber  ⁄  遥远的理想乡').waitFor();
  await page.evaluate(()=>window.test.setHome(false));
  await page.locator('.ht-assistant').first().waitFor();
  await shot('saber-chat');
  await page.evaluate(()=>window.test.setHome(true));
  await gallery();
  await card('steins').click();
  await theme('steins-alpha');
  await dismiss();
  await meter.waitFor();
  assert.equal(await picker.count(),2);
  assert.equal(await page.locator('.sg-intro h1').innerText(), '莫扎特Mozart');
  const homeText = ['.sg-intro p','.sg-kicker','.sidebar-rail [aria-label="新建会话"]','.composer-bar .pill','.recent-title','.recent-cwd','.sdb-trigger','.composer-input'];
  await checkContrast(homeText);
  await shot('alpha');
  assert.equal(await sweepCount(),0);
  await checkScore('sg-solo-score');
  await page.locator('.home-composer .sdb-trigger').click();
  await page.locator('.sdb-modal').waitFor();
  await page.keyboard.press('Escape');
  await page.locator('.sdb-modal').waitFor({state:'detached'});
  await input.fill('跨越世界线的草稿');
  await page.locator('.sg-music').click();
  await page.waitForFunction(() => window.audio[0]?.state === 'running');
  await page.mouse.move(1, 1);
  await checkScore('sg-solo-score');
  await page.locator('.sg-wave').waitFor();
  await page.locator('.sg-still').click();
  await noScore();
  assert.equal(await page.evaluate(() => window.audio[0].state),'running');
  await page.locator('.sg-still').click();
  await checkScore('sg-solo-score');
  assert.equal(await sweepCount(),0);
  await picker.last().click();
  await theme('steins-beta');
  await checkReadingChange('1.129848');
  await checkContrast([...homeText, '.composer-btn.send']);
  assert.equal(await sweepCount(),0);
  await checkScore('sg-solo-score');
  await shot('beta');
  await meter.click();
  await theme('steins-gate');
  await checkReadingChange('1.048596');
  assert.match(await meter.getAttribute('aria-label'), /1\.048596%/);
  assert.equal(await page.locator('.sg-tube').count(),7);
  assert.equal(await input.inputValue(),'跨越世界线的草稿');
  assert.deepEqual(await page.evaluate(() => window.audio.map(a=>a.state)),['running']);
  assert.equal(await sweepCount(),0);
  await checkScore('sg-duet-score');
  await shot('gate-playing');
  await page.emulateMedia({ reducedMotion:'reduce' });
  await noScore();
  await page.emulateMedia({ reducedMotion:'no-preference' });
  await checkScore('sg-duet-score');
  await page.locator('.sg-music').click();
  await page.waitForFunction(() => window.audio[0].state === 'suspended');
  await checkScore('sg-duet-score');
  await input.fill('');
  await checkContrast(homeText);
  await shot('gate');
  await page.emulateMedia({ reducedMotion:'reduce' });
  assert.equal(await page.locator('.sg-pulse').evaluate(el=>el.getAnimations().length),0);
  await page.emulateMedia({ reducedMotion:'no-preference' });
  await page.locator('.sg-clean').click();
  assert.equal(await input.isVisible(),false);
  await shot('gate-art');
  if (output) {
    await page.setViewportSize({width:2560, height:1080});
    await shot('gate-art-wide');
    await page.setViewportSize({width:1440, height:900});
  }
  await page.locator('.sg-clean').click();
  await page.locator('.sg-still').click();
  assert.equal(await page.locator('.sg-pulse').evaluate(el=>el.getAnimations().length),0);
  await gallery();
  await card('steins').click();
  await theme('steins-gate');
  await card('classic').click();
  await theme('ink-light');
  await card('steins').click();
  await theme('steins-gate');
  await dismiss();
  await page.waitForFunction(() => window.audio[0].state === 'closed');
  await page.reload({waitUntil:'domcontentloaded'});
  await meter.waitFor();
  await theme('steins-gate');
  assert.equal(await page.locator('.sg-sweep').count(), 0);
  assert.equal(await sweepCount(),0);
  await meter.click();
  await theme('steins-beta');
  await meter.click();
  await theme('steins-gate');
  await page.evaluate(()=>window.test.draft());
  await page.locator('.composer-actions .sdb-status-pill').waitFor();
  for (const [width,height] of [[1366,768],[1100,700],[960,600],[900,620],[800,550],[680,480],[640,470]]) {
    await page.setViewportSize({width,height});
    await checkActions();
    await shot(`gate-${width}`);
    const bounds = await page.evaluate(() => ['.home','.sg-meter','.composer-btn.send','.recent','.sg-music','.sdb-status-pill','.sdb-bar-btn-off'].map(sel=>document.querySelector(sel).getBoundingClientRect().toJSON()));
    for (const box of bounds.slice(1)) {
      assert.ok(box.x>=bounds[0].x && box.right<=width+1 && box.top>=bounds[0].top-1 && box.bottom<=height+1 && box.height>0, `${width}x${height} ${JSON.stringify(box)}`);
    }
  }
  await page.locator('.sdb-status-pill').click();
  await page.locator('.sdb-modal').waitFor();
  await page.keyboard.press('Escape');
  await page.locator('.sdb-modal').waitFor({state:'detached'});
  await page.getByRole('button',{name:'关闭指挥会话',exact:true}).click();
  await page.setViewportSize({width:1440,height:900});
  await page.locator('.sdb-trigger').waitFor();
  for (const id of ['alpha','beta','gate']) {
    if (id === 'gate') await meter.click();
    else await picker.nth(id === 'alpha' ? 0 : 1).click();
    await theme(`steins-${id}`);
    await page.evaluate(() => window.test.setHome(false));
    await page.locator('.ht-assistant').first().waitFor();
    await page.locator('.ht-assistant pre').first().waitFor();
    await shot(`chat-${id}`);
    await checkContrast(['.sg-chat-title strong','.sg-chat-title small','.ht-user-text','.ht-assistant','.ht-assistant pre','.composer-input','.composer-bar .pill','.sdb-trigger']);
    if (id !== 'gate') {
      const before = await sweepCount();
      await page.locator('.sidebar-rail [aria-label="新建会话"]').click();
      await picker.first().waitFor();
      assert.equal(await page.locator('.sg-sweep').count(),0);
      assert.equal(await sweepCount(),before, 'New conversation must not trigger a worldline sweep');
      await checkScore('sg-solo-score');
    }
  }
  assert.equal(await page.locator('.sg-chat-header .sg-tube').count(), 7);
  assert.equal(await meter.count(), 0);
  assert.equal(await picker.count(),0);
  const sessions = page.getByRole('dialog',{name:'全部会话管理器'});
  await page.getByRole('button',{name:'搜索全部会话',exact:true}).click();
  await sessions.waitFor();
  await page.keyboard.press('Escape');
  await sessions.waitFor({state:'detached'});
  await gallery();
  await card('xuandi').click();
  await dismiss();
  await page.evaluate(() => window.test.setHome(true));
  await picker.first().waitFor();
  assert.equal(await picker.count(),4);
  await picker.last().click();
  await theme('nanyuan-light');
  await shot('xuandi');
  await page.locator('.titlebar-side.rail-aligned').waitFor();
  for (const [id, count] of [['conan',2],['zhaolie',2],['classic',3],['xuandi',4]]) {
    await gallery();
    await card(id).click();
    await dismiss();
    assert.equal(await picker.count(), count);
    assert.equal(await page.locator('.home-composer .sdb-trigger').count(), 1);
    if (id === 'xuandi') await theme('nanyuan-light');
    for (const button of await picker.all()) {
      await button.click();
      assert.equal(await button.getAttribute('aria-pressed'), 'true');
      await checkActions();
      await page.setViewportSize({width: 960, height: 600});
      await checkActions();
      await page.setViewportSize({width: 640, height: 470});
      await checkActions();
      await page.setViewportSize({width: 1440, height: 900});
    }
  }
  // 启用前不能请求任何战斗素材，切出后原来的输入和页面几何必须恢复。
  assert.equal(await page.evaluate(() => performance.getEntriesByType('resource').filter(e => e.name.includes('/assets/shinjuku/')).length), 0);
  const audioCount = () => page.evaluate(() => window.audio.length);
  const beforeSound = await audioCount();
  const families = ['deepseek', 'claude', 'gpt', 'qwen', 'minimax', 'gemini'];
  await page.evaluate(() => window.test.setState(s => {
    s.modelOptions.lyra = {configOptions:[{id:'model', options:[
      {value:'relay/deepseek-v4', name:'DeepSeek V4'},
      {value:'openai/claude-opus-4/variant/high', name:'Claude Opus'},
      {value:'proxy/gpt-5.4', name:'GPT 5.4'},
      {value:'qwen3.6-plus', name:'千问 Plus'},
      {value:'relay/abc123', name:'转发 / MiniMax M3'},
      {value:'google/gemini-3-pro', name:'Gemini 3 Pro'},
    ]}]};
  }));
  const homeLayout = () => page.locator('.home-center').evaluate(el => [
    getComputedStyle(el).maxWidth, getComputedStyle(el).gap, ...Array.from(el.children).map(c => c.className),
  ]);
  await input.fill('跨主题保留的草稿');
  const originalLayout = await homeLayout();
  await gallery();
  await card('shinjuku').click();
  await theme('shinjuku');
  await dismiss();
  const stage = page.locator('.sj-stage');
  const phase = (family, value) => page.locator(`.sj-stage[data-team="${family}"][data-phase="${value}"]`).waitFor();
  await phase('deepseek','playing');
  assert.ok(page.workers().some(w => w.url().includes('shinjuku/stage.worker')));
  // 画面只读。唯一的切换入口是 Nova 输入框的原生模型菜单。
  const checkArtwork = async () => {
    assert.equal(await stage.locator('button, input, [role="switch"], [tabindex]').count(), 0);
    assert.equal(await stage.evaluate(el => getComputedStyle(el).pointerEvents), 'none');
    const picture = await stage.locator('.sj-picture').boundingBox();
    assert.ok(picture.width > 100 && picture.height > 50);
    // WebView2 闪屏回归：动态画布走 CPU，外层不建立 CSS 遮罩渲染层。
    assert.ok(await stage.evaluate(el => {
      const [base, fx] = el.querySelectorAll('canvas');
      const visible = [el, base.parentElement, base, fx].every(node => {
        const style = getComputedStyle(node);
        return style.maskImage === 'none' && style.visibility === 'visible';
      });
      const cpu = [base, fx].every(c => c.getContext('2d').getContextAttributes().willReadFrequently);
      const alpha = base.getContext('2d').getImageData(base.width / 2, base.height / 2, 1, 1).data[3];
      return visible && cpu && alpha === 255;
    }));
  };
  const pick = async (name) => {
    await page.locator('.home-composer .sel.wide button.pill').click();
    await page.locator('.sel-group-row:not(.sel-back)').filter({hasText:name}).first().click();
    await page.locator('.sel-models .sel-item').first().click();
  };
  await phase('deepseek','idle');
  await checkArtwork();
  await shot('shinjuku-home');
  const colors = new Set();
  for (const [index, family] of families.entries()) {
    if (index === 1) {
      // 延迟新分镜，确保上一帧和标题始终可见，直到新画面准备好。
      let release;
      const gate = new Promise(resolve => { release = resolve; });
      await page.route('**/claude-close.webp', async route => {
        await gate;
        await route.continue();
      }, { times: 1 });
      try {
        await Promise.all([page.waitForRequest('**/claude-close.webp'), pick('Claude')]);
        assert.equal(await stage.getAttribute('data-team'), 'deepseek');
        await checkArtwork();
      } finally {
        release();
      }
      await phase(family,'playing');
      await checkArtwork();
    } else if (index) {
      await pick(['DeepSeek','Claude','GPT','千问','MiniMax','Gemini'][index]);
      await phase(family,'playing');
    }
    colors.add(await stage.evaluate(el => getComputedStyle(el).getPropertyValue('--accent')));
    assert.equal(await input.inputValue(),'跨主题保留的草稿');
  }
  await phase('gemini','idle');
  assert.equal(colors.size, 6);
  assert.match(await page.evaluate(() => localStorage.getItem('fd:lastUsedModel')), /gemini/);
  await checkContrast(['.sj-place','.sj-pair','.sj-quote','.composer-input','.composer-bar .pill']);
  for (const [width,height] of [[960,600],[640,470],[1440,900]]) {
    await page.setViewportSize({width,height});
    await checkActions();
    await checkArtwork();
  }
  await page.emulateMedia({reducedMotion:'reduce'});
  await pick('Claude');
  await phase('claude','idle');
  await shot('shinjuku-claude');
  await page.emulateMedia({reducedMotion:'no-preference'});
  await gallery();
  await card('xuandi').click();
  await dismiss();
  await theme('nanyuan-light');
  assert.equal(await stage.count(),0);
  assert.deepEqual(await homeLayout(), originalLayout);
  assert.equal(await input.inputValue(),'跨主题保留的草稿');
  await page.evaluate(() => {
    window.test.setHome(false);
    window.test.setState(s => {s.model='relay/deepseek-v4';});
  });
  await page.locator('.ht-user-text').first().waitFor();
  const chatLayout = () => page.locator('.chat-primary').evaluate(el => Array.from(el.children).map(c => c.className));
  const originalChat = await chatLayout();
  await gallery();
  await card('shinjuku').click();
  await dismiss();
  await phase('deepseek','idle');
  await checkArtwork();
  const transcript = page.locator('.chat-body');
  const beforeChange = await transcript.boundingBox();
  const signatures = new Set();
  for (const [index, family] of families.entries()) {
    await page.evaluate(i => window.test.setState(s => {
      s.model = s.modelOptions.lyra.configOptions[0].options[i].value;
    }), index);
    await phase(family,index === 0 ? 'idle' : 'playing');
    assert.deepEqual(await transcript.boundingBox(), beforeChange);
    const names = await page.locator('.sj-mark').evaluate(el => el.getAnimations({subtree:true}).map(a=>a.animationName));
    assert.equal(names.length, 1, family);
    signatures.add(names[0]);
  }
  assert.equal(signatures.size, 6);
  await page.evaluate(() => window.test.setState(s => {s.model='proxy/gpt-5.4';}));
  await phase('gpt','playing');
  await phase('gpt','idle');
  await shot('shinjuku-chat');
  await page.evaluate(() => {
    window.test.setState(s => { s.threads[1].model='openai/claude-opus-4/variant/high'; });
    window.test.setSplit(true);
  });
  await phase('claude','idle');
  const paneColor = id => page.locator('.chat[data-pane-thread-id="'+id+'"]').evaluate(el => getComputedStyle(el).getPropertyValue('--accent'));
  const right = await paneColor('id1');
  assert.notEqual(await paneColor('id0'), right);
  // 禁用 Worker 后，分屏会话仍能走同一时间轴并完整出招。
  await page.evaluate(() => {
    window.savedWorker = window.Worker;
    window.Worker = undefined;
    window.test.setState(s => {s.model='qwen3.6-plus';});
  });
  await phase('qwen','playing');
  await page.evaluate(() => { window.Worker = window.savedWorker; delete window.savedWorker; });
  assert.equal(await paneColor('id1'),right);
  await page.evaluate(() => window.test.setSplit(false));
  await page.locator('.chat[data-pane-thread-id="id1"]').waitFor({state:'detached'});
  await page.emulateMedia({ reducedMotion:'reduce' });
  await page.evaluate(() => window.test.setState(s => {s.model='relay/abc123';}));
  await phase('minimax','idle');
  assert.equal(await page.locator('.sj-mark .sj-film').count(),1);
  await page.emulateMedia({ reducedMotion:'no-preference' });
  await checkArtwork();
  assert.deepEqual(await transcript.boundingBox(), beforeChange);
  await gallery();
  await card('classic').click();
  await dismiss();
  assert.equal(await stage.count(),0);
  assert.deepEqual(await chatLayout(), originalChat);
  assert.equal(await audioCount(),beforeSound);

  // Hold native replies so an earlier theme's settings:changed arrives after another choice.
  await page.evaluate(() => window.test.setHome(true));
  await page.locator('.home').waitFor();
  await page.evaluate(async () => {
    const {initStore, setTheme, state} = await import('/src/store.ts');
    const ipc = window.__TAURI_INTERNALS__, invoke = ipc.invoke;
    const callbacks = [];
    ipc.transformCallback = fn => callbacks.push(fn) - 1;
    window.writes = [];
    ipc.invoke = async (cmd, args) => {
      if (cmd === 'plugin:event|listen' && args.event === 'settings:changed') {
        window.pushSettings = theme => callbacks[args.handler]({payload: {
          ...state.settings, theme, modelFavorites: [], autoMode: true,
        }});
      }
      if (cmd === 'get_settings') return new Promise(() => {});
      if (cmd === 'patch_ui_preferences' && args.patch.theme) {
        return new Promise(resolve => window.writes.push({theme: args.patch.theme, resolve}));
      }
      return invoke(cmd, args);
    };
    window.test.selectTheme = setTheme;
    window.test.autoMode = () => state.settings.autoMode;
    void initStore();
  });
  await page.waitForFunction(() => !!window.pushSettings);
  await page.evaluate(() => {
    window.test.selectTheme('fate-saber');
    window.test.selectTheme('fate-gilgamesh');
    window.test.selectTheme('fate-assassin');
  });
  await theme('fate-assassin');
  await page.evaluate(() => {
    window.pushSettings('fate-saber');
    window.writes[0].resolve();
  });
  await page.waitForFunction(() => window.writes.length >= 2);
  assert.equal(await page.evaluate(() => document.documentElement.dataset.theme), 'fate-assassin');
  assert.equal(await page.evaluate(() => window.test.autoMode()), true, 'Other settings must still sync');
  assert.deepEqual(await page.evaluate(() => window.writes.map(w => w.theme)), ['fate-saber','fate-assassin']);
  await page.evaluate(() => {
    window.pushSettings('fate-assassin');
    window.writes[1].resolve();
  });
  await page.evaluate(() => window.pushSettings('fate-archer'));
  await theme('fate-archer');
  assert.deepEqual(errors,[]);
  console.log('Theme series, native home layout, divergence, audio, draft and preference checks passed.');
} finally {
  await browser?.close();
  await server?.close();
  await Promise.all([`${name}.html`,`${name}.tsx`].map(path=>rm(path,{force:true})));
}
