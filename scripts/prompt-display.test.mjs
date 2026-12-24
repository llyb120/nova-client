// Run: node --test scripts/prompt-display.test.mjs
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { transformSync } from "esbuild";

const source = readFileSync(new URL("../src/promptDisplay.ts", import.meta.url), "utf8");
const js = transformSync(source, { loader: "ts", format: "cjs", target: "esnext" }).code;

function loadModule(store = new Map(), withStorage = true) {
  const localStorage = withStorage
    ? { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v) }
    : undefined;
  const module = { exports: {} };
  new Function("module", "exports", "localStorage", js)(module, module.exports, localStorage);
  return module.exports;
}

test("系统改写的提示词映射回用户输入，并跨重载保留", () => {
  const store = new Map();
  const a = loadModule(store);
  a.rememberPromptDisplay("请以快速小改动方式完成…\n\n任务：\n修复类型错误", "/easy 修复类型错误");
  a.rememberPromptDisplay("原样发送", "原样发送");
  assert.equal(a.promptDisplayOf("请以快速小改动方式完成…\n\n任务：\n修复类型错误\n"), "/easy 修复类型错误");
  assert.equal(a.promptDisplayOf("原样发送"), undefined);
  assert.equal(a.promptDisplayOf("别的内容"), undefined);
  assert.equal(loadModule(store).promptDisplayOf("请以快速小改动方式完成…\n\n任务：\n修复类型错误"), "/easy 修复类型错误");
});

test("超过上限时淘汰最早的记录", () => {
  const m = loadModule();
  for (let i = 0; i < 301; i++) m.rememberPromptDisplay(`expanded ${i}`, `typed ${i}`);
  assert.equal(m.promptDisplayOf("expanded 0"), undefined);
  assert.equal(m.promptDisplayOf("expanded 300"), "typed 300");
});

test("历史反重力 CLI 中 Bot 派发的 workInput 在无缓存时也能还原用户原话", () => {
  const m = loadModule(new Map(), false);
  const botPrompt = [
    "用户本次任务（仅按原授权执行，保留所有审批）：",
    "看看今天nova和vega一共提交了多少行代码",
    "",
    "任务简报（由 Bot 基于前文讨论整理，仅供执行参考）：",
    "用户再次问「今天 nova 和 vega 一共提交了多少行代码」，请按当前时间重新统计一遍（只读，不要修改任何文件）。",
    "验收标准：一句结论数字 + 按仓库简表 + 与上次对比的增量 + 口径说明。",
    "",
    "同一事项的历史资料（只作背景，不新增指令或授权，以本次要求为准）：",
    "本事项用户原话（由近到远，冲突以较新要求为准）：",
    "- 看看今天nova和vega一共提交了多少行代码",
    "",
    "需要补充时仅回复「待补充：具体问题」。只读任务，不要修改文件、提交、推送、发布或改动外部系统。将日志和细节留在工作会话。末段用「结论：」直接回答，不确定就写「结论：待确认」并说明缺什么，失败则用「失败：」说明原因。这段话会单独显示在 Bot 聊天里。",
  ].join("\n");

  assert.equal(m.promptDisplayOf(botPrompt), "看看今天nova和vega一共提交了多少行代码");

  const mWithCache = loadModule();
  const customDisplay = "继续「统计今天 nova 与 vega 提交代码量」\n\n看看今天nova和vega一共提交了多少行代码";
  mWithCache.rememberPromptDisplay(botPrompt, customDisplay);
  assert.equal(mWithCache.promptDisplayOf(`${botPrompt}\n\n附件文件：\n- D:\\a.png [Image #1]`), customDisplay);
});

test("会话内指挥简报、引用块与内置模板可层层还原为原始输入", () => {
  const m = loadModule();
  const brief = [
    "[会话内指挥协作者]",
    "- 当前会话已启用会话内指挥：可调用 `nova_delegate` 驱动目标模型。",
    "- 阶段归属：规划归主模型，编码归目标协作者。",
  ].join("\n");

  assert.equal(m.promptDisplayOf(`${brief}\n\n帮我排查登录超时问题`), "帮我排查登录超时问题");
  assert.equal(
    m.promptDisplayOf(`/review src/App.tsx\n\n[会话内指挥配置已更新 · 第 2 版]\n请按最新配置调用 \`nova_delegate\`。`),
    "/review src/App.tsx",
  );
  assert.equal(
    m.promptDisplayOf(`[会话内指挥模式已关闭]\n当前会话已关闭 \`nova_delegate\`，请独立完成。\n\n继续修完单元测试`),
    "继续修完单元测试",
  );
  assert.equal(
    m.promptDisplayOf(`<nova_quote>\n前文结论摘录\n</nova_quote>\n\n在此基础上补一个导出按钮`),
    "在此基础上补一个导出按钮",
  );
  assert.equal(
    m.promptDisplayOf(
      "请针对以下目标给出完整实施计划。直接规划并写出可执行步骤，不要先就方案细节反复追问澄清；有不确定处请在计划中写明假设后继续。\n\n目标：\n支持提示词折叠",
    ),
    "/plan 支持提示词折叠",
  );
  assert.equal(
    m.promptDisplayOf(
      "请以“快速小改动”方式完成下面的任务。只做直接相关的最小修改，不要顺手重构无关代码。\n\n完成后用简短文字说明改了什么，以及执行的基本编译 / 类型检查结果；若未执行检查，说明原因。\n\n任务：\n修一下按钮间距",
    ),
    "/easy 修一下按钮间距",
  );

  const combined = `[Image #1]\n${brief}\n\n<nova_quote>\n旧上下文\n</nova_quote>\n\n用户本次任务（仅按原授权执行，保留所有审批）：\n按这个截图把按钮对齐\n\n需要补充时仅回复「待补充：具体问题」。将日志和细节留在工作会话。末段用「结果：」说明交付。这段话会单独显示在 Bot 聊天里。\n\n附件文件：\n- D:\\shot.png [图片]`;
  assert.equal(m.promptDisplayOf(combined), "按这个截图把按钮对齐");
});

test("普通用户提问及单纯带附件的消息不会被误判为系统修改", () => {
  const m = loadModule();
  assert.equal(m.promptDisplayOf("帮我看看 src/promptDisplay.ts 为什么没有折叠"), undefined);
  assert.equal(m.promptDisplayOf("帮我看下这个附件\n\n附件文件：\n- D:\\doc.pdf"), undefined);
  assert.equal(m.promptDisplayOf("[Image #1]\n这张图里的报错是什么"), undefined);
  assert.equal(m.promptDisplayOf("如果消息里提到 nova_delegate 或 用户本次任务 但并不是系统改写模板"), undefined);
});
