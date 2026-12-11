#!/usr/bin/env node
/**
 * 跨平台构建 Web / 手机 PWA 版 Starlink 静态产物（输出至 dist-web/）。
 *
 * 特性：
 *   - 使用相对路径 base="./"，可直接挂载到中转站任意子路径（如 /starlink/）；
 *   - 自动在 dist-web/version.json 写入当前版本号、渠道与构建时间，供服务端核对与自更新；
 *   - 传入 `--archive <path.tar.gz>` 时同时产出 tar.gz 压缩包及 `.sha256` 校验文件。
 */
import crypto from "node:crypto";
import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const rootDir = fileURLToPath(new URL("..", import.meta.url));
const viteBin = fileURLToPath(new URL("../node_modules/vite/bin/vite.js", import.meta.url));
const pkg = JSON.parse(fs.readFileSync(path.join(rootDir, "package.json"), "utf8"));

function parseArgs(argv) {
  const out = {
    version: process.env.NOVA_WEB_VERSION || pkg.version || "0.0.0",
    channel: process.env.NOVA_BUILD_CHANNEL || "release",
    archive: "",
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--version" && argv[i + 1]) out.version = argv[++i];
    else if (arg === "--channel" && argv[i + 1]) out.channel = argv[++i];
    else if (arg === "--archive" && argv[i + 1]) out.archive = argv[++i];
  }
  return out;
}

const opts = parseArgs(process.argv.slice(2));
const distWebDir = path.join(rootDir, "dist-web");

const child = spawn(process.execPath, [viteBin, "build"], {
  cwd: rootDir,
  stdio: "inherit",
  env: { ...process.env, NOVA_WEB_STARLINK: "1" },
});

child.on("exit", (code, signal) => {
  if (signal) process.kill(process.pid, signal);
  if ((code ?? 1) !== 0) process.exit(code ?? 1);

  const meta = {
    version: opts.version,
    channel: opts.channel,
    builtAt: new Date().toISOString(),
  };
  fs.writeFileSync(path.join(distWebDir, "version.json"), `${JSON.stringify(meta, null, 2)}\n`, "utf8");

  if (opts.archive) {
    const archivePath = path.resolve(rootDir, opts.archive);
    fs.mkdirSync(path.dirname(archivePath), { recursive: true });
    const tar = spawnSync("tar", ["-czf", archivePath, "-C", distWebDir, "."], { stdio: "inherit" });
    if (tar.status !== 0) {
      console.error(`[build-web] 打包 ${archivePath} 失败`);
      process.exit(tar.status ?? 1);
    }
    const sha256 = crypto.createHash("sha256").update(fs.readFileSync(archivePath)).digest("hex");
    fs.writeFileSync(`${archivePath}.sha256`, `${sha256}  ${path.basename(archivePath)}\n`, "utf8");
    console.log(`[build-web] 已生成 ${archivePath} (sha256: ${sha256})`);
  }

  process.exit(0);
});
