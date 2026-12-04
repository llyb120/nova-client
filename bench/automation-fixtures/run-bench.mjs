#!/usr/bin/env node
/**
 * Offline L1 Automation Benchmark Harness for Nova.
 *
 * Serves 8 deterministic local HTML fixtures covering high-risk browser automation patterns:
 *   1. Multi-step form
 *   2. No-confirm overlay dropdown (dismiss)
 *   3. Native JS confirm/prompt dialogs
 *   4. Nested iframe table
 *   5. 500-row virtualized scrolling list
 *   6. Hidden file input upload
 *   7. 3s async loader
 *   8. Canvas coordinate grid + Ctrl+C TSV copy
 *
 * Usage:
 *   node bench/automation-fixtures/run-bench.mjs --self-test [--json]
 *   node bench/automation-fixtures/run-bench.mjs --serve [--port 4179]
 */

import http from "node:http";
import fs from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));

export const FIXTURES = [
  { id: "01-form", file: "01-form.html", requiredMarkers: ['id="full-name"', 'id="submit-form"', 'data-testid="form-result"'] },
  { id: "02-dropdown", file: "02-dropdown.html", requiredMarkers: ['id="open-filter"', 'id="filter-menu"', 'data-testid="applied-filter"'] },
  { id: "03-dialog", file: "03-dialog.html", requiredMarkers: ['id="btn-confirm"', 'id="btn-prompt"', "window.confirm", "window.prompt"] },
  { id: "04-iframe", file: "04-iframe.html", requiredMarkers: ['id="data-frame"', "NV-101", "NV-202", 'data-testid="iframe-picked"'] },
  { id: "05-virtual-list", file: "05-virtual-list.html", requiredMarkers: ["TOTAL = 500", 'id="viewport"', 'data-testid="selected-row"'] },
  { id: "06-upload", file: "06-upload.html", requiredMarkers: ['type="file"', 'id="attachment-input"', 'data-testid="upload-status"'] },
  { id: "07-async-loader", file: "07-async-loader.html", requiredMarkers: ['id="confirm-ready"', "3000", 'data-testid="async-result"'] },
  { id: "08-canvas-grid", file: "08-canvas-grid.html", requiredMarkers: ['<canvas id="grid"', "clipboardData", 'data-testid="canvas-state"'] },
];

function percentile(values, p) {
  if (!values.length) return 0;
  const sorted = [...values].sort((a, b) => a - b);
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
  return Number(sorted[idx].toFixed(2));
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

export async function runSelfTest() {
  const { baseUrl, close } = await startFixtureServer(0);
  const scenes = [];
  const latencies = [];
  let textTokens = 0;

  try {
    const indexRes = await fetch(`${baseUrl}/`);
    if (indexRes.status !== 200) throw new Error(`Index returned HTTP ${indexRes.status}`);
    const indexHtml = await indexRes.text();

    for (const fixture of FIXTURES) {
      const t0 = performance.now();
      const res = await fetch(`${baseUrl}/${fixture.file}`);
      const html = await res.text();
      const elapsedMs = Number((performance.now() - t0).toFixed(2));
      latencies.push(elapsedMs);
      textTokens += Math.ceil(html.length / 4);

      const missing = fixture.requiredMarkers.filter((m) => !html.includes(m));
      const linkedInIndex = indexHtml.includes(`/${fixture.file}`);
      const ok = res.status === 200 && missing.length === 0 && linkedInIndex;
      scenes.push({
        id: fixture.id,
        url: `${baseUrl}/${fixture.file}`,
        ok,
        elapsedMs,
        bytes: Buffer.byteLength(html, "utf8"),
        missingMarkers: missing,
        linkedInIndex,
      });
    }
  } finally {
    await close();
  }

  const passed = scenes.filter((s) => s.ok).length;
  const failed = scenes.length - passed;
  return {
    suite: "nova-l1-offline-automation",
    mode: "self-test",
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
        `[bench] ${report.suite}: ${report.passed}/${report.totalScenes} passed ` +
          `(p50=${report.p50Ms}ms p95=${report.p95Ms}ms successRate=${(report.successRate * 100).toFixed(1)}%)`,
      );
      for (const s of report.scenes) {
        console.log(`  ${s.ok ? "PASS" : "FAIL"} ${s.id} (${s.elapsedMs}ms, ${s.bytes}B)`);
      }
    }
    if (report.failed > 0) process.exit(1);
  }
}
