import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { transform } from "@solidjs/compiler";
import { build, transformSync } from "esbuild";
import { chromium } from "playwright-core";

const repoRoot = fileURLToPath(new URL("..", import.meta.url));

async function compileAskCardFixture() {
  const entry = `
    import { createSignal } from "solid-js";
    import { render } from "@solidjs/web";
    import { buildAgyAskKeySteps } from "./src/agyTerminalPrompt";
    import { cliTurnsToGroups, partitionCliTurnAsks } from "./src/cliTurnsAdapter";
    import { TerminalAgyAskCard } from "./src/components/TerminalAgyAskCard";

    const initialAsk = {
      id: "8",
      stepIndex: 8,
      status: "pending" as const,
      timestamp: 1_700_000_005_000,
      questions: [
        {
          question: "「参数不要用环境变量，而是用 skill 标准的方式」你希望脚本采用哪种传参方式？",
          options: ["CLI 参数", "本地 config.json"],
          isMultiSelect: false,
        },
        {
          question: "新 skill 的目录位置如何处理？",
          options: ["仅创建在 C:\\\\Users\\\\油彬\\\\.nova\\\\skills\\\\sql-picker", "同步写入仓库"],
          isMultiSelect: false,
        },
        {
          question: "已确认后端日志实际字段名是 refer 而非 reference，查询和提取策略选哪种？",
          options: ["(Recommended) 查 CLS 的 refer 字段做包含匹配", "精确匹配 URL"],
          isMultiSelect: false,
        },
      ],
    };

    const [ask, setAsk] = createSignal(initialAsk);
    const [submitting, setSubmitting] = createSignal(false);
    const [responses, setResponses] = createSignal<Array<{ stepIndex: number; text: string }>>([]);
    const submissionsLog: Array<{ askId: string; submissions: unknown[]; steps: unknown[] }> = [];

    (window as unknown as Record<string, unknown>).__askTest = {
      submissionsLog,
      setSubmitting,
      completeAskAndReply(replyText: string) {
        const last = submissionsLog[submissionsLog.length - 1];
        setSubmitting(false);
        setAsk({
          ...initialAsk,
          status: "answered",
          questions: [
            { ...initialAsk.questions[0], answers: ["看看skill的规范是用什么"] },
            { ...initialAsk.questions[1], answers: [initialAsk.questions[1].options[0]] },
            { ...initialAsk.questions[2], answers: [initialAsk.questions[2].options[0]] },
          ],
        });
        setResponses([{ stepIndex: 14, text: replyText }]);
        return last;
      },
    };

    function App() {
      const turn = () => ({
        index: 1,
        prompt: "创建 sql-picker skill",
        promptTimestamp: 1_700_000_000_000,
        asks: [ask()],
        responses: responses(),
      });
      const groups = () => cliTurnsToGroups([turn()], { running: responses().length === 0, phase: responses().length === 0 ? "reviewing" : "idle" });
      const partitioned = () => partitionCliTurnAsks(turn());

      return (
        <div class="turn-fixture">
          <div class="slot-before">
            {partitioned().beforeConclusion.map((item) => (
              <TerminalAgyAskCard
                ask={item}
                interactive={false}
                submitting={submitting()}
                touchedInTerminal={false}
                terminalReady={true}
                agyPhase="idle"
              />
            ))}
          </div>
          <div class="slot-conclusion">
            {groups()[0]?.body
              .filter((b) => b.type === "assistant")
              .map((b) => (
                <div class="assistant-reply">{(b as { text: string }).text}</div>
              ))}
          </div>
          <div class="slot-after">
            {partitioned().afterConclusion.map((item) => (
              <TerminalAgyAskCard
                ask={item}
                interactive={true}
                submitting={submitting()}
                touchedInTerminal={false}
                terminalReady={true}
                agyPhase="reviewing"
                onSubmit={(target, subs) => {
                  setSubmitting(true);
                  submissionsLog.push({
                    askId: target.id,
                    submissions: subs,
                    steps: buildAgyAskKeySteps(target.questions, subs),
                  });
                }}
              />
            ))}
          </div>
        </div>
      );
    }

    render(() => <App />, document.getElementById("root")!);
  `;

  const { outputFiles } = await build({
    stdin: {
      contents: transform(entry, { filename: "ask-card-fixture.tsx", dev: true }).code,
      resolveDir: repoRoot,
      loader: "ts",
    },
    bundle: true,
    write: false,
    platform: "browser",
    format: "esm",
    conditions: ["browser", "development"],
    loader: { ".css": "empty" },
    plugins: [
      {
        name: "ask-card-fixture-mocks",
        setup(builder) {
          builder.onResolve({ filter: /\.\/Markdown$/ }, () => ({
            path: "Markdown",
            namespace: "mock",
          }));
          builder.onLoad({ filter: /.*/, namespace: "mock" }, () => ({
            loader: "js",
            contents: "export function Markdown(props) { return props.text; }",
          }));
          builder.onLoad({ filter: /\.tsx$/ }, async ({ path }) => ({
            loader: "ts",
            contents: transform(readFileSync(path, "utf8"), { filename: path, dev: true }).code,
          }));
        },
      },
    ],
  });
  return outputFiles[0].text;
}

test("sendTerminalKeySteps waits for PTY output settle across custom write-in transitions", async () => {
  const source = readFileSync(new URL("../src/terminalSessions.ts", import.meta.url), "utf8");
  const startIdx = source.indexOf("export async function sendTerminalKeySteps(");
  const endIdx = source.indexOf("export async function sendTerminalSwarmBoardToggle(");
  const waitStart = source.indexOf("export async function waitForTerminalIdleSettle(");
  const waitEnd = source.indexOf("function activeThreadTerminalTab(");
  assert.ok(startIdx > 0 && endIdx > startIdx && waitStart > 0 && waitEnd > waitStart);

  const snippet =
    source.slice(waitStart, waitEnd).replace("export ", "") +
    "\n" +
    source.slice(startIdx, endIdx).replace("export ", "");
  const sendTerminalKeySteps = new Function(
    "sendTerminalInput",
    "window",
    transformSync(snippet, { loader: "ts" }).code + "; return sendTerminalKeySteps;",
  );

  const events = [];
  const tab = {
    disposed: false,
    writeErrorSeq: 0,
    lastOutputAt: Date.now(),
    ready: Promise.resolve(),
    input: Promise.resolve(),
    terminal: { options: { disableStdin: false } },
    status: () => "running",
    error: () => "",
    runInputTx: (fn) => fn(),
    awaitWriteGuard: async () => {},
    sendBytes: (bytes) => {
      events.push({ type: "bytes", bytes: Array.from(bytes), at: Date.now() });
      // Simulate TUI echoing/redrawing on entering write-in (0x33) or confirming write-in (0x0d)
      if (bytes[0] === 0x33 || bytes[0] === 0x0d) {
        tab.lastOutputAt = Date.now();
      }
    },
  };
  const fakeSendInput = async (_tab, text) => {
    events.push({ type: "text", text, at: Date.now() });
    tab.lastOutputAt = Date.now();
    return true;
  };

  const run = sendTerminalKeySteps(fakeSendInput, globalThis);
  const ok = await run(tab, [
    { kind: "bytes", bytes: new Uint8Array([0x33]), delayAfterMs: 150 },
    { kind: "text", text: "看看skill的规范是用什么", delayAfterMs: 100 },
    { kind: "bytes", bytes: new Uint8Array([0x0d]), delayAfterMs: 150 },
    { kind: "bytes", bytes: new Uint8Array([0x31]), delayAfterMs: 85 },
    { kind: "bytes", bytes: new Uint8Array([0x31]), delayAfterMs: 85 },
  ]);
  assert.equal(ok, true);
  assert.deepEqual(
    events.map((e) => (e.type === "text" ? e.text : e.bytes)),
    [[0x33], "看看skill的规范是用什么", [0x0d], [0x31], [0x31]],
  );
  assert.ok(events[1].at - events[0].at >= 140, "waited for write-in box settle before typing text");
  assert.ok(events[2].at - events[1].at >= 90, "waited for text echo settle before Enter");
  assert.ok(events[3].at - events[2].at >= 140, "waited for Q2 mount settle before sending Q2 option");
});

test("TerminalAgyAskCard handles first-question manual input, Enter progression, duplicate-submit lock, and post-ask reply ordering", async () => {
  const executablePath = [
    process.env.TEST_BROWSER,
    chromium.executablePath(),
    `${process.env["ProgramFiles(x86)"]}/Microsoft/Edge/Application/msedge.exe`,
    "/usr/bin/chromium",
  ].find((p) => p && existsSync(p));
  assert.ok(executablePath, "Set TEST_BROWSER to an installed Chromium or Edge");

  const bundleCode = await compileAskCardFixture();
  const css = readFileSync(new URL("../src/components/WorkspaceTerminal.css", import.meta.url), "utf8");

  const browser = await chromium.launch({ headless: true, executablePath });
  try {
    const page = await browser.newPage({ viewport: { width: 1080, height: 800 } });
    const pageErrors = [];
    page.on("pageerror", (err) => pageErrors.push(err.stack || err.message));

    const html = `<!doctype html><html><head><meta charset="utf-8"><style>${css}</style></head><body><div id="root"></div><script type="module">${bundleCode}</script></body></html>`;
    await page.route("http://ask-card.test/", (route) =>
      route.fulfill({ status: 200, contentType: "text/html; charset=utf-8", body: html }),
    );
    await page.goto("http://ask-card.test/", { waitUntil: "load" });

    const card = page.locator(".terminal-agy-ask-card.is-pending");
    await card.waitFor();
    assert.equal(await card.getAttribute("data-editing"), "", "pending ask card stays pinned in HtmlTranscript virtual window");

    const qBlocks = card.locator(".terminal-agy-ask-qblock");
    assert.equal(await qBlocks.count(), 3);
    const submitBtn = card.getByRole("button", { name: "提交回答" });
    assert.equal(await submitBtn.isDisabled(), true);

    // 1. Empty / whitespace custom input + Enter on Question 1 must NOT submit and keeps focus for retry.
    const q1Input = qBlocks.nth(0).locator(".terminal-agy-ask-custom");
    await q1Input.focus();
    await q1Input.fill("   ");
    await q1Input.press("Enter");
    assert.equal(await submitBtn.isDisabled(), true);
    assert.equal(await page.evaluate(() => window.__askTest.submissionsLog.length), 0);

    // 2. Selecting an option on Q1 then typing manual custom text clears single-select option,
    //    and pressing Enter advances focus to Question 2 instead of prematurely skipping Q2/Q3.
    const q1Opt1 = qBlocks.nth(0).locator(".terminal-agy-ask-option").first();
    await q1Opt1.click();
    assert.equal(await q1Opt1.getAttribute("aria-pressed"), "true");

    await q1Input.fill("看看skill的规范是用什么");
    assert.equal(await q1Opt1.getAttribute("aria-pressed"), "false", "custom text overrides single-select option");
    await q1Input.press("Enter");

    const focusedInQ2 = await page.evaluate(() => {
      const q2 = document.querySelectorAll(".terminal-agy-ask-qblock")[1];
      return !!q2 && q2.contains(document.activeElement);
    });
    assert.equal(focusedInQ2, true, "Enter on answered Q1 advances focus to unanswered Q2");
    assert.equal(await page.evaluate(() => window.__askTest.submissionsLog.length), 0, "did not submit prematurely before Q2/Q3");

    // 3. Select options on Q2 and Q3, then press Enter on Q1 input (all questions answered) -> submits once and locks controls.
    await qBlocks.nth(1).locator(".terminal-agy-ask-option").first().click();
    await qBlocks.nth(2).locator(".terminal-agy-ask-option").first().click();
    await q1Input.focus();
    await q1Input.press("Enter");

    assert.equal(await card.getByRole("button", { name: "正在提交…" }).isDisabled(), true);
    assert.match((await card.locator(".terminal-agy-ask-badge").textContent()) ?? "", /已提交，同步中/);
    assert.equal(await q1Input.isDisabled(), true);

    // Attempt duplicate click / Enter while submitting -> ignored.
    await page.evaluate(() => {
      document.querySelector(".perm-btn.allow")?.click();
    });
    const logCount = await page.evaluate(() => window.__askTest.submissionsLog.length);
    assert.equal(logCount, 1, "submitting lock prevents duplicate submission");

    // 4. Resolve ask and deliver follow-up CLI conclusion -> answered card moves above the new reply!
    const replyText = "你希望参数用哪种方式：1. CLI 参数 + 可选 config.json（推荐） 2. 纯 CLI 参数";
    const submitted = await page.evaluate((txt) => window.__askTest.completeAskAndReply(txt), replyText);
    assert.deepEqual(submitted.submissions, [
      { selectedIndices: [], customText: "看看skill的规范是用什么", skipped: false },
      { selectedIndices: [0], customText: "", skipped: false },
      { selectedIndices: [0], customText: "", skipped: false },
    ]);

    const resolvedCard = page.locator(".terminal-agy-ask-card.is-resolved");
    await resolvedCard.waitFor();
    const replyEl = page.locator(".assistant-reply");
    await replyEl.waitFor();

    const orderOk = await page.evaluate(() => {
      const askBox = document.querySelector(".terminal-agy-ask-card.is-resolved").getBoundingClientRect();
      const replyBox = document.querySelector(".assistant-reply").getBoundingClientRect();
      return askBox.bottom <= replyBox.top + 1;
    });
    assert.equal(orderOk, true, "resolved 已回答提问 card renders above the post-ask CLI reply");
    assert.deepEqual(pageErrors, []);
  } finally {
    await browser.close();
  }
});
