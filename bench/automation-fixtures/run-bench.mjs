#!/usr/bin/env node
/**
 * Offline L1 Automation Benchmark & Headless Runtime Verifier for Nova.
 *
 * Serves deterministic local HTML fixtures covering high-risk browser automation patterns
 * and verifies real Headless Chrome + page_runtime.js execution across all scenes:
 *   1. Multi-step form (type + selectOption + locateTarget)
 *   2. No-confirm overlay dropdown (overlay detection + outsidePoint dismiss)
 *   3. Native JS confirm/prompt dialogs (CDP dialog interception + handling)
 *   4. Nested iframe table (hasIframes + subframe action & postMessage)
 *   5. 500-row virtualized scrolling list (1500x760 narrow scroller + 500-row collectList)
 *   6. Hidden file input upload (findFileInput + DOM.setFileInputFiles)
 *   7. Async loader (reactive MutationObserver waitUntilInPage)
 *   8. Canvas coordinate grid + deterministic Ctrl+C TSV clipboard capture
 *   9. Async report, recycled rows, name ambiguity and Shadow DOM predicates
 *  10. Delayed form validation, DOM remount, truncated values and redirected focus
 *
 * Usage:
 *   node bench/automation-fixtures/run-bench.mjs --self-test [--json]
 *   node bench/automation-fixtures/run-bench.mjs --serve [--port 4179]
 */

import assert from "node:assert/strict";
import http from "node:http";
import fs from "node:fs/promises";
import fsSync from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PAGE_RUNTIME_PATH = path.resolve(__dirname, "../../src-tauri/src/browser/page_runtime.js");

export const FIXTURES = [
  { id: "01-form", file: "01-form.html", requiredMarkers: ['id="full-name"', 'id="submit-form"', 'data-testid="form-result"'] },
  { id: "02-dropdown", file: "02-dropdown.html", requiredMarkers: ['id="open-filter"', 'id="filter-menu"', 'data-testid="applied-filter"'] },
  { id: "03-dialog", file: "03-dialog.html", requiredMarkers: ['id="btn-confirm"', 'id="btn-prompt"', "window.confirm", "window.prompt"] },
  { id: "04-iframe", file: "04-iframe.html", requiredMarkers: ['id="data-frame"', "NV-101", "NV-202", 'data-testid="iframe-picked"'] },
  { id: "05-virtual-list", file: "05-virtual-list.html", requiredMarkers: ["TOTAL = 500", 'id="viewport"', 'data-testid="selected-row"'] },
  { id: "06-upload", file: "06-upload.html", requiredMarkers: ['type="file"', 'id="attachment-input"', 'data-testid="upload-status"'] },
  { id: "07-async-loader", file: "07-async-loader.html", requiredMarkers: ['id="confirm-ready"', "3000", 'data-testid="async-result"'] },
  { id: "08-canvas-grid", file: "08-canvas-grid.html", requiredMarkers: ['<canvas id="grid"', "clipboardData", 'data-testid="canvas-state"'] },
  { id: "09-report", file: "09-report.html", requiredMarkers: ["PO-217", "aria-busy", "attachShadow"] },
  { id: "10-edit", file: "10-edit.html", requiredMarkers: ["Validate draft", "redirect", "truncated"] },
];

function percentile(values, p) {
  if (!values.length) return 0;
  const sorted = [...values].sort((a, b) => a - b);
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
  return Number(sorted[idx].toFixed(2));
}

function findChromeBinary() {
  if (process.env.CHROME_BIN && fsSync.existsSync(process.env.CHROME_BIN)) {
    return process.env.CHROME_BIN;
  }
  const candidates = process.platform === "win32"
    ? [
        path.join(process.env["PROGRAMFILES"] || "C:\\Program Files", "Google\\Chrome\\Application\\chrome.exe"),
        path.join(process.env["PROGRAMFILES(X86)"] || "C:\\Program Files (x86)", "Google\\Chrome\\Application\\chrome.exe"),
        path.join(process.env["LOCALAPPDATA"] || "", "Google\\Chrome\\Application\\chrome.exe"),
        path.join(process.env["PROGRAMFILES(X86)"] || "C:\\Program Files (x86)", "Microsoft\\Edge\\Application\\msedge.exe"),
        path.join(process.env["PROGRAMFILES"] || "C:\\Program Files", "Microsoft\\Edge\\Application\\msedge.exe"),
      ]
    : process.platform === "darwin"
      ? [
          "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
          "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ]
      : [
          "/usr/bin/google-chrome",
          "/usr/bin/google-chrome-stable",
          "/usr/bin/chromium",
          "/usr/bin/chromium-browser",
        ];
  return candidates.find((p) => p && fsSync.existsSync(p)) || null;
}

export async function startFixtureServer(port = 0) {
  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url || "/", "http://127.0.0.1");
      const name = url.pathname === "/" ? "index.html" : path.basename(url.pathname);
      if (!name.endsWith(".html")) {
        res.writeHead(404, { "Content-Type": "text/plain; charset=utf-8" });
        res.end("Not Found");
        return;
      }
      const html = await fs.readFile(path.join(__dirname, name), "utf8");
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" });
      res.end(html);
    } catch {
      res.writeHead(404, { "Content-Type": "text/plain; charset=utf-8" });
      res.end("Not Found");
    }
  });

  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, "127.0.0.1", resolve);
  });
  const addr = server.address();
  return {
    server,
    baseUrl: `http://127.0.0.1:${addr.port}`,
    close: () => new Promise((resolve) => server.close(resolve)),
  };
}

async function launchHeadlessCdp(chromeBin, runtimeSource) {
  const userDataDir = await fs.mkdtemp(path.join(os.tmpdir(), "nova-bench-chrome-"));
  const proc = spawn(
    chromeBin,
    [
      "--headless=new",
      `--user-data-dir=${userDataDir}`,
      "--no-first-run",
      "--no-default-browser-check",
      "--window-size=1500,760",
      "--force-device-scale-factor=1",
      "--remote-debugging-port=0",
      "about:blank",
    ],
    { stdio: ["ignore", "ignore", "pipe"], windowsHide: true },
  );

  // Drain Chrome's stderr pipe even on a noisy runner. Keep only the tail for startup errors.
  let diagnostics = "";
  proc.stderr.setEncoding("utf8");
  proc.stderr.on("data", chunk => { diagnostics = (diagnostics + chunk).slice(-2048); });
  const portFile = path.join(userDataDir, "DevToolsActivePort");
  let wsUrl = null;
  const deadline = Date.now() + (process.env.CI ? 30000 : 10000);
  while (Date.now() < deadline && proc.exitCode === null && proc.signalCode === null) {
    try {
      const raw = await fs.readFile(portFile, "utf8");
      const [portLine, pathLine] = raw.trim().split(/\r?\n/);
      if (portLine && pathLine) {
        wsUrl = `ws://127.0.0.1:${portLine.trim()}${pathLine.trim()}`;
        break;
      }
    } catch {}
    await new Promise((r) => setTimeout(r, 50));
  }
  if (!wsUrl) {
    const reason = proc.exitCode !== null || proc.signalCode !== null
      ? `Headless Chrome exited before DevToolsActivePort (${proc.exitCode ?? proc.signalCode})`
      : "Timed out waiting for Headless Chrome DevToolsActivePort";
    proc.kill();
    throw new Error(`${reason}\n${diagnostics.trim()}`);
  }

  const ws = new WebSocket(wsUrl);
  await new Promise((resolve, reject) => {
    ws.addEventListener("open", resolve, { once: true });
    ws.addEventListener("error", reject, { once: true });
  });

  let nextId = 1;
  const pending = new Map();
  const listeners = new Map();
  ws.addEventListener("message", (ev) => {
    const msg = JSON.parse(String(ev.data));
    if (msg.id && pending.has(msg.id)) {
      const p = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) p.reject(new Error(msg.error.message || "CDP error"));
      else p.resolve(msg.result || {});
    } else if (msg.method) {
      const list = listeners.get(msg.method);
      if (list) for (const fn of [...list]) fn(msg.params || {}, msg.sessionId || null);
    }
  });

  const call = (method, params = {}, sessionId = null, timeoutMs = 8000) =>
    new Promise((resolve, reject) => {
      const id = nextId++;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`CDP ${method} timed out`));
      }, timeoutMs);
      pending.set(id, {
        resolve: (v) => { clearTimeout(timer); resolve(v); },
        reject: (e) => { clearTimeout(timer); reject(e); },
      });
      const payload = { id, method, params };
      if (sessionId) payload.sessionId = sessionId;
      ws.send(JSON.stringify(payload));
    });

  const on = (method, fn) => {
    let set = listeners.get(method);
    if (!set) { set = new Set(); listeners.set(method, set); }
    set.add(fn);
    return () => set.delete(fn);
  };

  const created = await call("Target.createTarget", { url: "about:blank" });
  const attached = await call("Target.attachToTarget", { targetId: created.targetId, flatten: true });
  const sid = attached.sessionId;
  await Promise.all([
    call("Page.enable", {}, sid),
    call("Runtime.enable", {}, sid),
    call("DOM.enable", {}, sid),
    call("Page.addScriptToEvaluateOnNewDocument", { source: runtimeSource, worldName: "nova" }, sid),
  ]);

  const gotoAndReady = async (url) => {
    const loaded = new Promise((resolve) => {
      const off = on("Page.loadEventFired", (_p, s) => {
        if (s === sid) { off(); resolve(); }
      });
      setTimeout(() => { off(); resolve(); }, 3000);
    });
    await call("Page.navigate", { url }, sid);
    await loaded;
    const tree = await call("Page.getFrameTree", {}, sid);
    const mainFrameId = tree.frameTree.frame.id;
    const world = await call("Page.createIsolatedWorld", { frameId: mainFrameId, worldName: "nova" }, sid);
    const ctxId = world.executionContextId;
    const hasRt = await call("Runtime.evaluate", {
      expression: "Boolean(globalThis.__novaBrowser)",
      contextId: ctxId,
      returnByValue: true,
    }, sid);
    if (!hasRt?.result?.value) {
      await call("Runtime.evaluate", { expression: runtimeSource, contextId: ctxId }, sid);
    }
    return { mainFrameId, ctxId, frameTree: tree.frameTree };
  };

  const evalNova = async (ctxId, expr) => {
    const r = await call("Runtime.evaluate", {
      expression: expr,
      contextId: ctxId,
      returnByValue: true,
      awaitPromise: true,
    }, sid, 15000);
    if (r.exceptionDetails) {
      throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text || "evalNova failed");
    }
    return r.result?.value;
  };

  const evalMain = async (expr) => {
    const r = await call("Runtime.evaluate", {
      expression: expr,
      returnByValue: true,
      awaitPromise: true,
    }, sid, 8000);
    return r.result?.value;
  };

  const clickAt = async (x, y) => {
    await call("Input.dispatchMouseEvent", { type: "mouseMoved", x, y }, sid);
    await call("Input.dispatchMouseEvent", { type: "mousePressed", x, y, button: "left", clickCount: 1 }, sid);
    await call("Input.dispatchMouseEvent", { type: "mouseReleased", x, y, button: "left", clickCount: 1 }, sid);
  };

  const cleanup = async () => {
    try { ws.close(); } catch {}
    try { proc.kill(); } catch {}
    await new Promise((r) => setTimeout(r, 80));
    await fs.rm(userDataDir, { recursive: true, force: true }).catch(() => {});
  };

  return { sid, call, on, gotoAndReady, evalNova, evalMain, clickAt, cleanup, userDataDir };
}

async function verifySceneInHeadless(cdp, id, url) {
  if (id === "01-form") {
    const { ctxId } = await cdp.gotoAndReady(url);
    const obs = await cdp.evalNova(ctxId, "__novaBrowser.observe({ maxItems: 50 })");
    const nameItem = obs.items.find((i) => i.name.includes("Full Name") || i.name.includes("Ada"));
    const deptItem = obs.items.find((i) => i.role === "select");
    const nextBtn = obs.items.find((i) => i.name.includes("Next Step"));
    if (!nameItem || !deptItem || !nextBtn) throw new Error("01-form missing step-1 items");
    await cdp.clickAt(nameItem.x, nameItem.y);
    await cdp.call("Input.insertText", { text: "Ada Lovelace" }, cdp.sid);
    await cdp.evalNova(ctxId, `__novaBrowser.selectOption(${deptItem.id}, "Engineering")`);
    await cdp.clickAt(nextBtn.x, nextBtn.y);
    const codeLoc = await cdp.evalNova(ctxId, `__novaBrowser.locateTarget({ role: "textbox", name: "Project Code" }, "type")`);
    await cdp.clickAt(codeLoc.x, codeLoc.y);
    await cdp.call("Input.insertText", { text: "NOVA-2026" }, cdp.sid);
    const agreeLoc = await cdp.evalNova(ctxId, `__novaBrowser.locateTarget({ role: "checkbox" }, "click")`);
    await cdp.clickAt(agreeLoc.x, agreeLoc.y);
    const subLoc = await cdp.evalNova(ctxId, `__novaBrowser.locateTarget({ role: "button", name: "Submit Application" }, "click")`);
    await cdp.clickAt(subLoc.x, subLoc.y);
    const txt = await cdp.evalMain(`document.getElementById("result").textContent`);
    const parsed = JSON.parse(txt || "{}");
    if (!parsed.ok || parsed.payload?.department !== "engineering" || !parsed.payload?.agreed) {
      throw new Error(`01-form unexpected result: ${txt}`);
    }
    return { itemsObserved: obs.items.length };
  }

  if (id === "02-dropdown") {
    const { ctxId } = await cdp.gotoAndReady(url);
    const obs1 = await cdp.evalNova(ctxId, "__novaBrowser.observe({ maxItems: 30 })");
    const openBtn = obs1.items.find((i) => i.name.includes("Filter Regions"));
    await cdp.clickAt(openBtn.x, openBtn.y);
    const obs2 = await cdp.evalNova(ctxId, "__novaBrowser.observe({ maxItems: 30 })");
    if (!obs2.overlay || obs2.overlay.hasConfirm !== false || !Array.isArray(obs2.overlay.outsidePoint)) {
      throw new Error(`02-dropdown failed to detect no-confirm overlay: ${JSON.stringify(obs2.overlay)}`);
    }
    const apac = obs2.items.find((i) => i.name.includes("APAC"));
    await cdp.clickAt(apac.x, apac.y);
    await cdp.clickAt(obs2.overlay.outsidePoint[0], obs2.overlay.outsidePoint[1]);
    const applied = await cdp.evalMain(`document.getElementById("applied-filter").textContent`);
    if (applied !== "Applied: APAC") throw new Error(`02-dropdown expected Applied: APAC, got ${applied}`);
    return { overlayKind: obs2.overlay.kind };
  }

  if (id === "03-dialog") {
    const { ctxId } = await cdp.gotoAndReady(url);
    const obs = await cdp.evalNova(ctxId, "__novaBrowser.observe({ maxItems: 20 })");
    const promptBtn = obs.items.find((i) => i.name.includes("Trigger Prompt"));
    const off = cdp.on("Page.javascriptDialogOpening", () => {
      off();
      void cdp.call("Page.handleJavaScriptDialog", { accept: true, promptText: "R3-PASS" }, cdp.sid);
    });
    await cdp.clickAt(promptBtn.x, promptBtn.y);
    const out = await cdp.evalMain(`document.getElementById("dialog-result").textContent`);
    if (!String(out).includes("R3-PASS")) throw new Error(`03-dialog failed: ${out}`);
    return { dialogResult: out };
  }

  if (id === "04-iframe") {
    const { ctxId } = await cdp.gotoAndReady(url);
    const obs = await cdp.evalNova(ctxId, "__novaBrowser.observe({ maxItems: 30 })");
    if (!obs.hasIframes) throw new Error("04-iframe did not set hasIframes=true");
    const tree = await cdp.call("Page.getFrameTree", {}, cdp.sid);
    const childFid = tree.frameTree.childFrames?.[0]?.frame?.id;
    if (!childFid) throw new Error("04-iframe child frame missing");
    const subWorld = await cdp.call("Page.createIsolatedWorld", { frameId: childFid, worldName: "nova" }, cdp.sid);
    await cdp.evalNova(subWorld.executionContextId, `document.getElementById("pick-202").click()`);
    await new Promise((r) => setTimeout(r, 40));
    const picked = await cdp.evalMain(`document.getElementById("iframe-picked").textContent`);
    if (!String(picked).includes("NV-202")) throw new Error(`04-iframe expected NV-202, got ${picked}`);
    return { picked };
  }

  if (id === "05-virtual-list") {
    const { ctxId } = await cdp.gotoAndReady(url);
    const obs = await cdp.evalNova(ctxId, "__novaBrowser.observe({ maxItems: 60 })");
    if (!obs.scrollInfo || obs.scrollInfo.moreBelow < 10000) {
      throw new Error(`05-virtual-list failed to detect narrow 460px virtual scroller at 1500x760: ${JSON.stringify(obs.scrollInfo)}`);
    }
    if (!obs.virtualGrid) {
      throw new Error("05-virtual-list failed to emit virtualGrid hint");
    }
    const collected = await cdp.evalNova(ctxId, "__novaBrowser.collectList({ maxItems: 500 })");
    if (collected.totalCollected !== 500 || !(collected.scrollsDone >= 15)) {
      throw new Error(`05-virtual-list expected 500 collected rows, got ${collected.totalCollected} (scrollsDone=${collected.scrollsDone})`);
    }
    const delayed = await cdp.gotoAndReady(url + "?delayed");
    const slow = await cdp.evalNova(delayed.ctxId,
      '__novaBrowser.collectList({containerSelector:"#viewport", maxItems:500})');
    const codes = Array.from({ length: 500 }, (_, i) => "ITEM-" + String(i + 1).padStart(4, "0"));
    for (const batch of [collected, slow]) {
      assert.deepEqual(batch.items.map(item => item.text.match(/ITEM-\d+/)?.[0]), codes);
    }
    return { totalCollected: collected.totalCollected, scrollsDone: collected.scrollsDone, delayedRows: slow.totalCollected };
  }

  if (id === "06-upload") {
    const { ctxId } = await cdp.gotoAndReady(url);
    const sampleFile = path.join(cdp.userDataDir, "bench-report.csv");
    await fs.writeFile(sampleFile, "col1,col2\n1,2\n", "utf8");
    const fileObj = await cdp.call("Runtime.evaluate", {
      expression: "__novaBrowser.findFileInput(null, null)",
      contextId: ctxId,
      returnByValue: false,
    }, cdp.sid);
    if (!fileObj?.result?.objectId) throw new Error("06-upload findFileInput returned null");
    await cdp.call("DOM.setFileInputFiles", { objectId: fileObj.result.objectId, files: [sampleFile] }, cdp.sid);
    const status = await cdp.evalMain(`document.getElementById("upload-status").textContent`);
    if (!String(status).includes("bench-report.csv")) throw new Error(`06-upload failed: ${status}`);
    return { status };
  }

  if (id === "07-async-loader") {
    const { ctxId } = await cdp.gotoAndReady(`${url}?ms=320`);
    const waitRes = await cdp.evalNova(ctxId, `__novaBrowser.waitUntilInPage({ text: "Report Ready (Q4-2026)" }, 3000)`);
    if (!waitRes?.ok) throw new Error(`07-async-loader waitUntilInPage failed: ${JSON.stringify(waitRes)}`);
    const btnLoc = await cdp.evalNova(ctxId, `__novaBrowser.locateTarget({ role: "button", name: "Confirm Loaded Report" }, "click")`);
    await cdp.clickAt(btnLoc.x, btnLoc.y);
    const resTxt = await cdp.evalMain(`document.getElementById("async-result").textContent`);
    if (resTxt !== "CONFIRMED:Q4-2026") throw new Error(`07-async-loader expected CONFIRMED:Q4-2026, got ${resTxt}`);
    return { waitMs: waitRes.ms };
  }

  if (id === "08-canvas-grid") {
    const { ctxId } = await cdp.gotoAndReady(url);
    const obs = await cdp.evalNova(ctxId, "__novaBrowser.observe({ maxItems: 20 })");
    const cv = obs.items.find((i) => Array.isArray(i.canvas));
    if (!cv) throw new Error("08-canvas-grid canvas element not indexed");
    const hitX = cv.rect[0] + 180;
    const hitY = cv.rect[1] + 75;
    await cdp.clickAt(hitX, hitY);
    const state = await cdp.evalMain(`document.getElementById("canvas-state").textContent`);
    if (!String(state).includes('"value":"120"')) throw new Error(`08-canvas-grid click state mismatch: ${state}`);
    await cdp.evalMain(`(() => { const p = DataTransfer.prototype; p.__orig = p.setData; p.setData = function(f, d) { p.__cap = String(d || ""); return p.__orig.apply(this, arguments); }; })()`);
    await cdp.call("Input.dispatchKeyEvent", { type: "keyDown", key: "c", code: "KeyC", windowsVirtualKeyCode: 67, modifiers: 2, commands: ["copy"] }, cdp.sid);
    await cdp.call("Input.dispatchKeyEvent", { type: "keyUp", key: "c", code: "KeyC", windowsVirtualKeyCode: 67, modifiers: 2 }, cdp.sid);
    const tsv = await cdp.evalMain(`(() => { const p = DataTransfer.prototype; const v = p.__cap || ""; if (p.__orig) { p.setData = p.__orig; delete p.__orig; } delete p.__cap; return v; })()`);
    if (!String(tsv).includes("Revenue\t120\t145\t180")) {
      throw new Error(`08-canvas-grid TSV copy capture failed: ${tsv}`);
    }
    return { rowsCopied: String(tsv).split("\n").length };
  }

  if (id === "09-report") {
    const { ctxId } = await cdp.gotoAndReady(url);
    const run = expr => cdp.evalNova(ctxId, "__novaBrowser." + expr);
    const click = async id => {
      const pt = await run(`resolve(${id}, "click")`);
      await cdp.clickAt(pt.x, pt.y);
    };
    for (const text of ["SAVING", "ACTIVE_JOB", "HIDDEN_ONLY", "STYLE_ONLY"]) {
      const present = text === "SAVING" || text === "ACTIVE_JOB";
      const wait = await run(`waitUntilInPage({text:"${text}"},0)`);
      assert.equal(wait.ok, present, text);
      assert.equal(wait.checks[0].ok, present);
      assert.equal((await run(`checkExpect({goneText:"${text}"})`)).ok, !present);
    }
    const first = await run("observe()");
    const row = first.items.find(i => i.name.includes("PO-217"));
    assert.ok(row);
    await assert.rejects(run('locateTarget({name:"详情",role:"button"},"click")'), /同等匹配/);
    await assert.rejects(run('locateTarget({role:"button"},"click")'), /同等匹配/);
    await click(first.items.find(i => i.name === "本月").id);
    await assert.rejects(click(row.id), /筛选/);
    const pending = await run("observe()");
    assert.equal(pending.loadingHint.needsApply, true);
    assert.ok(!pending.items.some(i => i.name.includes("详情")));
    await run("beginActionEpoch()");
    await click(pending.items.find(i => i.name === "查询").id);
    await Promise.all([
      run("awaitActionSettle(30,90,20,1000)"),
      assert.rejects(run('locateTarget({selector:"tr:first-child button"},"click")'), /目标行已变化/),
    ]);
    assert.equal((await run('checkExpect({text:"本月报表已更新"})')).ok, true);
    await assert.rejects(click(row.id), /目标行已变化/);
    const next = await run("observe()");
    await click(next.items.find(i => i.name.includes("PO-217")).id);
    const opened = await cdp.evalMain('document.querySelector("#opened").textContent');
    assert.equal(opened, "本月报表已更新/PO-217");
    // A permanently busy sidebar should neither expose its old controls
    // nor add a one-second wait to an unrelated edit.
    await cdp.evalMain(`document.body.insertAdjacentHTML("beforeend",
      '<aside role="list" aria-busy="true"><div role="listitem"><button>Old alert</button></div></aside>')`);
    const withSidebar = await run("observe()");
    assert.ok(!withSidebar.items.some(i => i.name.includes("Old alert")));
    await run("beginActionEpoch()");
    await cdp.evalMain('document.querySelector("#opened").textContent = "Edited"');
    const edit = await run("awaitActionSettle(30,90,20,1000)");
    assert.ok(edit.changed && edit.ms < 800, JSON.stringify(edit));
    return { opened, unrelatedEditMs: edit.ms };
  }
  if (id === "10-edit") {
    const { ctxId } = await cdp.gotoAndReady(url);
    const run = expr => cdp.evalNova(ctxId, "__novaBrowser." + expr);
    const first = await run("observe()");
    const number = name => first.items.find(i => i.name === name).id;
    const draft = number("Draft");
    const preview = number("Open preview");
    const click = async pt => cdp.clickAt(pt.x, pt.y);
    const validate = async () => click(await run(`resolve(${number("Validate draft")},"click")`));
    await validate();
    await click(await run(`resolve(${preview},"click")`));
    await validate();
    await click(await run('locateTarget({name:"Open preview",role:"button"},"click")'));
    assert.equal(await cdp.evalMain('document.querySelector("#status").textContent'), "preview 2");
    await cdp.evalMain(`(() => {
      const edit = document.querySelector("#draft");
      const marker = document.createElement("span");
      edit.replaceWith(marker);
      setTimeout(() => marker.replaceWith(edit), 80);
    })()`);
    await click(await run(`resolve(${draft},"type")`));
    for (const value of ["complete", "truncated", "redirect"]) {
      assert.ok((await run(`waitEditableFocus(${draft},180)`)).focused);
      assert.ok(await run(`clearFocusedInput(${draft})`));
      await cdp.call("Input.insertText", { text: value }, cdp.sid);
      const ver = await run(`verifyTyped(${draft},"${value}",true,"",true)`);
      assert.equal(ver.ok, value === "complete", JSON.stringify(ver));
    }
    assert.equal(await run(`clearFocusedInput(${draft})`), false);
    assert.equal(await cdp.evalMain('document.querySelector("#other").value'), "keep");
    await cdp.evalMain(`(() => {
      const original = document.querySelector("#open");
      const different = original.cloneNode(true);
      different.dataset.testid = "preview-other-order";
      original.replaceWith(different);
    })()`);
    assert.equal(await run(`resolve(${preview},"click").then(() => false, () => true)`), true);
    return { previews: 2, blockedSubmissions: 2, wrongTargetBlocked: true };
  }
  return {};
}

export async function runSelfTest() {
  const { baseUrl, close } = await startFixtureServer(0);
  const scenes = [];
  const latencies = [];
  let textTokens = 0;
  const chromeBin = findChromeBinary();
  const runtimeRaw = await fs.readFile(PAGE_RUNTIME_PATH, "utf8");
  const runtimeStamped = runtimeRaw.replaceAll("__NOVA_RUNTIME_HASH__", "bench-r3");
  let cdp = null;

  try {
    const indexRes = await fetch(`${baseUrl}/`);
    if (indexRes.status !== 200) throw new Error(`Index returned HTTP ${indexRes.status}`);
    const indexHtml = await indexRes.text();

    if (chromeBin && typeof WebSocket === "function") {
      cdp = await launchHeadlessCdp(chromeBin, runtimeStamped);
    }

    for (const fixture of FIXTURES) {
      const t0 = performance.now();
      const res = await fetch(`${baseUrl}/${fixture.file}`);
      const html = await res.text();
      textTokens += Math.ceil(html.length / 4);

      const missing = fixture.requiredMarkers.filter((m) => !html.includes(m));
      const linkedInIndex = indexHtml.includes(`/${fixture.file}`);
      let runtimeOk = true;
      let runtimeError = null;
      let runtimeDetail = null;
      if (cdp) {
        try {
          runtimeDetail = await verifySceneInHeadless(cdp, fixture.id, `${baseUrl}/${fixture.file}`);
        } catch (err) {
          runtimeOk = false;
          runtimeError = String(err?.message || err);
        }
      }

      const elapsedMs = Number((performance.now() - t0).toFixed(2));
      latencies.push(elapsedMs);
      const ok = res.status === 200 && missing.length === 0 && linkedInIndex && runtimeOk;
      scenes.push({
        id: fixture.id,
        url: `${baseUrl}/${fixture.file}`,
        ok,
        elapsedMs,
        bytes: Buffer.byteLength(html, "utf8"),
        missingMarkers: missing,
        linkedInIndex,
        runtimeVerified: Boolean(cdp),
        ...(runtimeDetail ? { runtimeDetail } : {}),
        ...(runtimeError ? { runtimeError } : {}),
      });
    }
  } finally {
    if (cdp) await cdp.cleanup();
    await close();
  }

  const passed = scenes.filter((s) => s.ok).length;
  const failed = scenes.length - passed;
  return {
    suite: "nova-l1-offline-automation",
    mode: cdp ? "headless-cdp" : "static-only",
    totalScenes: scenes.length,
    passed,
    failed,
    p50Ms: percentile(latencies, 50),
    p95Ms: percentile(latencies, 95),
    rounds: scenes.length,
    visualTokens: 0,
    textTokens,
    cacheHitRate: 1.0,
    successRate: scenes.length ? Number((passed / scenes.length).toFixed(4)) : 0,
    scenes,
  };
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const args = new Set(process.argv.slice(2));
  if (args.has("--serve")) {
    const portArgIdx = process.argv.indexOf("--port");
    const port = portArgIdx >= 0 ? Number(process.argv[portArgIdx + 1] || 4179) : 4179;
    const srv = await startFixtureServer(port);
    console.log(`Nova L1 automation fixtures listening at ${srv.baseUrl}`);
  } else {
    const report = await runSelfTest();
    if (args.has("--json")) {
      console.log(JSON.stringify(report, null, 2));
    } else {
      console.log(
        `[bench] ${report.suite} (${report.mode}): ${report.passed}/${report.totalScenes} passed ` +
          `(p50=${report.p50Ms}ms p95=${report.p95Ms}ms successRate=${(report.successRate * 100).toFixed(1)}%)`,
      );
      for (const s of report.scenes) {
        const extra = s.runtimeError ? ` — ERROR: ${s.runtimeError}` : (s.runtimeDetail ? ` ${JSON.stringify(s.runtimeDetail)}` : "");
        console.log(`  ${s.ok ? "PASS" : "FAIL"} ${s.id} (${s.elapsedMs}ms, ${s.bytes}B)${extra}`);
      }
    }
    if (report.failed > 0) process.exit(1);
  }
}
