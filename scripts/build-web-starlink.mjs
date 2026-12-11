#!/usr/bin/env node
/**
 * 跨平台构建 Web / 手机 PWA 版 Starlink 静态产物（输出至 dist-web/）。
 * 使用相对路径 base="./"，可直接挂载到中转站任意子路径（如 /starlink/）。
 */
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const rootDir = fileURLToPath(new URL("..", import.meta.url));
const viteBin = fileURLToPath(new URL("../node_modules/vite/bin/vite.js", import.meta.url));

const child = spawn(process.execPath, [viteBin, "build"], {
  cwd: rootDir,
  stdio: "inherit",
  env: { ...process.env, NOVA_WEB_STARLINK: "1" },
});

child.on("exit", (code, signal) => {
  if (signal) process.kill(process.pid, signal);
  process.exit(code ?? 1);
});
