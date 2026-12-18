// Real Starlink web app and browser. Fixture data only. No model, terminal, or browser commands are executed.
import assert from "node:assert/strict";

const file = "long-workspace-file-23456789101234567890.md";

export function tabFixtures(settings, meta, thread) {
  const chats = [meta, ...[2, 3, 4].map(n => ({
    ...meta, id: "chat-" + n, title: "会话 " + n + " 横向多标签切换验证", starred: n === 3, unreadTurns: n === 4 ? 1 : 0,
  })), { ...meta, id: "term", title: "终端会话", terminalThread: true, terminalConfig: { initCommand: "", shell: "", args: [] } }];
  const full = chats.map((chat, i) => ({ ...chat, items: i ? [] : thread.items }));
  const now = Date.now();
  const task = {
    id: "sched", name: "每日检查的定时任务", color: "accent", enabled: true, cwd: meta.cwd, prompt: "复核",
    schedule: { kind: "daily", hour: 10, minute: 0 }, session: { agentKind: "lyra" },
    misfirePolicy: "skip", concurrencyPolicy: "skip", createdAt: now, updatedAt: now, nextRunAt: now, dirValid: true,
  };
  const tabs = [1, 2, 3].map(n => ({ tag: "t" + n, title: "浏览器标签页 " + n + " 很长的标题", url: "about:blank" }));
  return (cmd, payload) => {
    switch (cmd) {
      case "get_settings": return { ...settings, knowledgeGraphEnabled: true, headlessBrowserEnabled: true, lyraScheduler: "ctf" };
      case "get_relay_status": return { enabled: true, connected: true, server: "", name: "office-pc" };
      case "list_threads": return chats;
      case "load_threads": return [chats, full];
      case "get_thread":
      case "get_thread_view": return full.find(t => t.id === payload.threadId);
      case "list_workspace_directory": return {
        entries: ["README.md", file].map(name => ({ name, path: name, directory: false })), truncated: false,
      };
      case "workspace_git_status": return { repo: meta.cwd, files: [] };
      case "inspect_thread_context": return { systemPrompt: "Demo", prefix: [], workspace: [] };
      case "inspect_project_memory": return { frozen: [], shallow: [], shallowEntries: [] };
      case "headless_browser_new_tab": {
        const created = { tag: "new", title: "新增网页", url: "about:blank" };
        tabs.push(created);
        return created;
      }
      case "headless_browser_close_tab":
        assert.equal(payload.tabTag, "new");
        tabs.pop();
        return null;
      case "headless_browser_view": return { enabled: true, connected: true, running: true, tabTag: payload.tabTag || "t1", tabs };
      case "schedule_list": return [task];
      case "schedule_occurrences": return [{ taskId: task.id, at: now, run: null }];
      case "schedule_preview_next": return { ok: true, nextRuns: [now], humanText: "", error: null };
      case "directory_exists": return true;
      case "get_global_agent_instructions": return { content: "", path: "", targets: [], triggers: [] };
      case "get_lyra_config": return {};
      case "jianpu_status": return { recording: false };
      case "get_lyra_presets":
      case "list_team_skills":
      case "vault_list":
      case "knowledge_graph":
      case "jianpu_list":
      case "schedule_list_runs": return [];
    }
  };
}

export async function testMobileTabs(page, width, snapshot) {
  const find = s => page.locator(s);
  const button = name => page.getByRole("button", { name, exact: true }).first();
  const shot = name => snapshot(width + "-" + name);
  const settle = () => page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done()))));
  const size = async (w, h) => { await page.setViewportSize({ width: w, height: h }); await settle(); };
  const fit = async selector => {
    await settle();
    const overflows = await find(selector).evaluateAll(nodes => nodes.filter(el => el.clientWidth && el.scrollWidth > el.clientWidth + 1)
      .map(el => [el.className, el.scrollWidth - el.clientWidth]));
    assert.deepEqual(overflows, [], selector + " should fit its container");
    assert.equal(await page.getByText("SolidJS 界面错误", { exact: true }).count(), 0);
  };
  // Check before tap() can auto-scroll the target. Catch overlays and offscreen close buttons.
  const reachable = async el => {
    await el.waitFor();
    await settle();
    const ok = await el.evaluate(node => {
      const r = node.getBoundingClientRect(), v = visualViewport;
      return r.width >= 28 && r.height >= 28 && r.left >= -1 && r.right <= innerWidth + 1 &&
        r.top >= v.offsetTop - 1 && r.bottom <= v.height + v.offsetTop + 1 &&
        node.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2));
    });
    assert.ok(ok, String(el) + " should be in view and tappable");
  };
  const nav = async label => {
    await button("打开导航").tap();
    await find('.rail-btn[aria-label="' + label + '"]').tap();
  };
  const visit = async (selector, count, extra) => {
    await find(selector).first().waitFor();
    assert.equal(await find(selector).count(), count, selector);
    for (const el of await find(selector).all()) {
      const name = (await el.innerText()).trim();
      await el.tap();
      await settle();
      if (extra) await extra(name);
      await fit("body, .modal-body, .global-right-dock, .workspace-panel");
    }
  };

  await size(width, 780);
  await page.reload();
  await find(".mobile-bar").waitFor();
  await button("打开导航").tap();
  await find(".mobile-host").tap();
  await reachable(find(".settings-tab.active").filter({ hasText: "Starlink" }));
  await button("关闭设置").tap();
  await nav("设置");
  await visit(".settings-tab", 14, async name => {
    await reachable(button("关闭设置"));
    assert.equal(await find(".settings-modal > .modal-body").evaluate(el => el.scrollTop), 0);
    if (name === "Lyra") {
      await shot("lyra");
      await visit(".lyra-tabs button", 6);
    } else if (name === "高级选项") {
      const scheduler = find(".settings-group").filter({ hasText: "Lyra 调度" }).locator("select");
      assert.deepEqual(await scheduler.locator("option").evaluateAll(options => options.map(o => o.value)), ["default", "ctf"]);
      assert.equal(await scheduler.inputValue(), "ctf");
    } else if (name === "通用") {
      await find(".terminal-menu-head-actions button").last().tap();
      await fit(".terminal-menu-config, .terminal-menu-card");
      await shot("terminal-config");
    } else if (name === "用量统计") await visit(".usage-toolbar [role=tab]", 7);
  });
  await button("关闭设置").tap();
  await button("搜索会话").tap();
  await find(".session-search-input input").focus();
  // Emulate a keyboard that pans the visual viewport without shrinking the layout viewport.
  await page.evaluate(() => {
    Object.defineProperties(visualViewport, { height: { value: 390, configurable: true }, offsetTop: { value: 55, configurable: true } });
    visualViewport.dispatchEvent(new Event("resize"));
  });
  await reachable(find(".session-search-input button"));
  await shot("search-keyboard");
  await page.evaluate(() => {
    delete visualViewport.height;
    delete visualViewport.offsetTop;
    visualViewport.dispatchEvent(new Event("resize"));
  });
  await visit(".session-manager-tab", 6);
  await find(".session-manager-tab").first().tap();
  const open = async name => find(".session-manager-row .session-search-recent-main").filter({ hasText: name }).first().tap();
  await open("移动端 Starlink");
  const input = find(".chat-foot textarea.composer-input").first();
  await input.fill("切换后保留");
  await size(width, 405);
  await reachable(input);
  await shot("keyboard");
  await size(width, 780);
  await button("打开工作区").tap();
  await visit(".workspace-modes button[aria-pressed]", 8, async name => {
    await reachable(button("返回会话"));
    if (name === "时间线") return;
    await reachable(button("关闭文件面板"));
    if (name === "文件") {
      const treeItem = name => page.getByRole("treeitem", { name, exact: true });
      await treeItem("README.md").tap();
      await button("打开文件").tap();
      await treeItem(file).tap();
      await reachable(button("关闭 " + file));
      await shot("files");
      await button("编辑").tap();
      await find(".workspace-code-editor .cm-content").first().focus();
      await size(width, 405);
      await reachable(button("预览"));
      await shot("editor");
      await size(width, 780);
      await button("预览").tap();
      await visit(".workspace-tab [role=tab]", 2);
      await button("关闭 " + file).tap();
      await reachable(button("关闭 README.md"));
    } else if (name === "浏览器") {
      await visit(".browser-tab", 3, async title => {
        await page.getByRole("tab", { name: title, selected: true }).waitFor({ timeout: 1800 });
        await reachable(find(".browser-tab-wrap.active .browser-tab-close"));
      });
      await button("新建标签页").tap();
      await page.getByRole("tab", { name: "新增网页", selected: true }).waitFor();
      const close = find(".browser-tab-wrap.active .browser-tab-close");
      await reachable(close);
      await shot("browser-tabs");
      await close.tap();
      await page.getByRole("tab", { name: "新增网页" }).waitFor({ state: "detached" });
      await reachable(close);
      await button("开始操作").tap();
      await find(".browser-text-input").first().focus();
      await size(width, 405);
      await reachable(button("退出操作"));
      await shot("browser-controls");
      await size(width, 780);
      await button("退出操作").tap();
    }
  });
  await button("返回会话").tap();
  for (const name of ["会话 2", "会话 3", "会话 4", "终端会话"]) {
    await button("全部会话").tap();
    await open(name);
    await reachable(find(".session-tab.active .session-tab-close"));
  }
  await size(width, 405);
  await reachable(find(".terminal-mobile-keys button").first());
  await shot("terminal");
  await button("当前标签操作").tap();
  await find(".tab-ctx-menu").waitFor();
  assert.equal(await find(".tab-ctx-summary-title").innerText(), "终端会话");
  await shot("tab-menu");
  await find(".tab-ctx-menu").evaluate(el => el.scrollTop = el.scrollHeight);
  await reachable(find(".tab-ctx-menu .ctx-item").last());
  await button("打开导航").tap();
  await find(".mobile-scrim").tap({ position: { x: width - 10, y: 120 } });
  await size(width, 780);
  const strip = find(".session-tab-strip").first();
  const bounds = await strip.boundingBox();
  const before = await strip.evaluate(el => el.scrollLeft);
  const touch = await page.context().newCDPSession(page);
  try {
    for (let step = 0; step <= 10; step++) {
      await touch.send("Input.dispatchTouchEvent", {
        type: step ? "touchMove" : "touchStart",
        touchPoints: [{ x: bounds.x + 45 + 17 * step, y: bounds.y + bounds.height - 18 }],
      });
    }
    await touch.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
    await settle();
    assert.ok(await strip.evaluate(el => el.scrollLeft) < before, "Swipe scrolls the tab strip");
    assert.equal(await find(".session-tab.active").getAttribute("data-tab-id"), "term");
  } finally {
    await touch.detach();
  }
  await find(".session-tab").first().tap();
  assert.equal(await input.inputValue(), "切换后保留");
  await find('[data-tab-id="chat-2"] .session-tab-close').tap();
  await find('[data-tab-id="chat-2"]').waitFor({ state: "detached" });
  assert.equal(await find(".session-tab").count(), 4);
  await nav("日程表");
  await visit(".sched-view-btn", 4, async name => {
    if (name === "列表") await visit(".sched-subtab", 2);
    await shot("schedule-" + name);
  });
  await find(".sched-header-new").tap();
  await visit(".stm-rule-seg button", 6);
  await find(".stm-modal .modal-head button").tap();
  await nav("知识图谱");
  await reachable(button("剑谱"));
  await button("剑谱").tap();
  await fit(".jianpu-body, .jianpu-detail");
  assert.ok((await find(".jianpu-detail").boundingBox()).width >= width - 40);
  await shot("jianpu");
  await button("← 知识图谱").tap();
  await nav("收件箱");
  await find(".modal .modal-head button").first().tap();
  await nav("外观");
  await find(".settings-tab.active").filter({ hasText: "外观" }).waitFor();
  await button("关闭设置").tap();
  await nav("搜索全部会话");
  await find(".session-search-input button").tap();
  await nav("新建会话");
  await find(".home-composer").waitFor();
  await size(1280, 800);
  await find(".mobile-bar").waitFor({ state: "hidden" });
  await find('.rail-btn[aria-label="设置"]').tap();
  await find(".settings-modal").waitFor();
  assert.ok((await find(".settings-modal").boundingBox()).width < 1100);
  assert.equal(await find(".settings-tabs").evaluate(el => getComputedStyle(el).flexDirection), "column");
  await shot("desktop-settings");
  await button("关闭设置").tap();
  console.log("PASS", width, "touch tabs, keyboard, workspace, terminal, schedule, graph, settings, desktop");
}
