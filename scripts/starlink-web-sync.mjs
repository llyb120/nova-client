#!/usr/bin/env node
/**
 * 单台服务端 Starlink Web 静态产物自动同步工具（零第三方依赖）。
 *
 * 从 GitHub Releases 拉取最新 `starlink-web-{ver}.tar.gz`，校验 SHA-256 后解压并原子切换
 * `<targetRoot>/current` 软链（保留最近 5 个版本便于秒级回滚）。
 *
 * 既可由 cron / systemd timer 定时执行，也可由 `starlink-web-server.mjs` 内置轮询与 Webhook 调用。
 *
 * 用法：
 *   node scripts/starlink-web-sync.mjs --repo llyb120/nova-client --dir /var/www/starlink [--channel release|develop]
 */
import crypto from "node:crypto";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const DEFAULT_KEEP = 5;
const ARCHIVE_RE = /^starlink-web-(\d+(?:\.\d+)+(?:[-+][0-9A-Za-z.-]+)?)\.tar\.gz$/i;

export function readDeployedMeta(dir) {
  try {
    const file = path.join(dir, "version.json");
    if (!fs.existsSync(file)) return null;
    const parsed = JSON.parse(fs.readFileSync(file, "utf8"));
    return {
      version: typeof parsed.version === "string" ? parsed.version : "",
      channel: typeof parsed.channel === "string" ? parsed.channel : "",
      builtAt: typeof parsed.builtAt === "string" ? parsed.builtAt : "",
    };
  } catch {
    return null;
  }
}

export function normalizeTagVersion(tag) {
  const raw = String(tag || "").trim();
  if (raw.startsWith("dev-v")) return raw.slice(5);
  if (raw.startsWith("v")) return raw.slice(1);
  return raw;
}

function buildHeaders(githubToken, accept = "application/vnd.github+json") {
  const headers = {
    Accept: accept,
    "User-Agent": "nova-starlink-web-sync",
  };
  if (githubToken) headers.Authorization = `Bearer ${githubToken}`;
  return headers;
}

async function fetchReleaseMeta({ repo, channel, githubToken, apiBase }) {
  const base = (apiBase || "https://api.github.com").replace(/\/+$/, "");
  if (channel === "release") {
    const res = await fetch(`${base}/repos/${repo}/releases/latest`, {
      headers: buildHeaders(githubToken),
    });
    if (!res.ok) throw new Error(`查询 GitHub Release 失败：HTTP ${res.status}`);
    return res.json();
  }
  const res = await fetch(`${base}/repos/${repo}/releases?per_page=20`, {
    headers: buildHeaders(githubToken),
  });
  if (!res.ok) throw new Error(`查询 GitHub Releases 列表失败：HTTP ${res.status}`);
  const list = await res.json();
  const prefix = channel === "develop" ? "dev-v" : `${channel}-v`;
  const hit = (Array.isArray(list) ? list : []).find(
    (rel) => !rel.draft && typeof rel.tag_name === "string" && rel.tag_name.startsWith(prefix),
  );
  if (!hit) throw new Error(`未找到渠道 ${channel}（${prefix}*）的可用 Release`);
  return hit;
}

function findWebAssets(release) {
  const assets = Array.isArray(release?.assets) ? release.assets : [];
  const archive = assets.find((a) => typeof a.name === "string" && ARCHIVE_RE.test(a.name));
  if (!archive) return null;
  const checksum = assets.find((a) => a.name === `${archive.name}.sha256`) || null;
  const match = ARCHIVE_RE.exec(archive.name);
  return {
    tag: String(release.tag_name || ""),
    version: match ? match[1] : normalizeTagVersion(release.tag_name),
    archiveName: archive.name,
    archiveUrl: archive.browser_download_url || archive.url,
    checksumUrl: checksum ? (checksum.browser_download_url || checksum.url) : null,
  };
}

async function downloadBuffer(url, githubToken) {
  const res = await fetch(url, {
    headers: buildHeaders(githubToken, "application/octet-stream"),
    redirect: "follow",
  });
  if (!res.ok) throw new Error(`下载 ${url} 失败：HTTP ${res.status}`);
  return Buffer.from(await res.arrayBuffer());
}

function parseSha256Text(text) {
  const first = String(text || "").trim().split(/\s+/)[0] || "";
  if (!/^[0-9a-fA-F]{64}$/.test(first)) {
    throw new Error("无效的 .sha256 校验文件内容");
  }
  return first.toLowerCase();
}

function switchCurrentLinkAtomically(targetRoot, releaseDir) {
  const currentLink = path.join(targetRoot, "current");
  if (process.platform === "win32") {
    // Windows 下目录联接无法直接覆盖已有路径，采用快速替换联接。
    if (fs.existsSync(currentLink)) {
      fs.rmSync(currentLink, { recursive: true, force: true });
    }
    fs.symlinkSync(releaseDir, currentLink, "junction");
    return;
  }
  const stagingLink = path.join(targetRoot, `.current.next.${process.pid}.${Date.now()}`);
  try { fs.unlinkSync(stagingLink); } catch { /* ignore */ }
  fs.symlinkSync(releaseDir, stagingLink, "dir");
  fs.renameSync(stagingLink, currentLink);
}

function pruneOldReleases(releasesDir, keepCount, activeDirName) {
  const entries = fs.readdirSync(releasesDir, { withFileTypes: true })
    .filter((d) => d.isDirectory() && !d.name.includes(".tmp."))
    .map((d) => {
      const full = path.join(releasesDir, d.name);
      const stat = fs.statSync(full);
      return { name: d.name, full, mtimeMs: stat.mtimeMs };
    })
    .sort((a, b) => b.mtimeMs - a.mtimeMs);
  for (const entry of entries.slice(Math.max(1, keepCount))) {
    if (entry.name === activeDirName) continue;
    fs.rmSync(entry.full, { recursive: true, force: true });
  }
}

export async function syncStarlinkWebRelease(options) {
  const targetRoot = path.resolve(options.targetRoot);
  const channel = options.channel || "release";
  const keepCount = Number(options.keepCount || DEFAULT_KEEP);
  const githubToken = options.githubToken || process.env.GITHUB_TOKEN || "";
  const currentDir = path.join(targetRoot, "current");
  const currentMeta = readDeployedMeta(currentDir);

  let tag = options.tag || "";
  let version = options.version || "";
  let archiveUrl = options.assetUrl || "";
  let expectedSha256 = options.sha256 ? String(options.sha256).trim().toLowerCase() : "";
  let checksumUrl = null;

  if (!archiveUrl) {
    if (!options.repo) throw new Error("请提供 --repo <owner/repo> 或直连 assetUrl");
    const release = await fetchReleaseMeta({
      repo: options.repo,
      channel,
      githubToken,
      apiBase: options.apiBase,
    });
    const found = findWebAssets(release);
    if (!found) {
      return { updated: false, reason: "release-missing-web-asset", currentVersion: currentMeta?.version || "" };
    }
    tag = found.tag;
    version = found.version;
    archiveUrl = found.archiveUrl;
    checksumUrl = found.checksumUrl;
  } else {
    if (!version && tag) version = normalizeTagVersion(tag);
    if (!tag && version) tag = channel === "release" ? `v${version}` : `${channel}-v${version}`;
  }

  if (!options.force && currentMeta?.version && version && currentMeta.version === version) {
    return { updated: false, reason: "up-to-date", version, tag };
  }

  if (!expectedSha256 && checksumUrl) {
    const shaBuf = await downloadBuffer(checksumUrl, githubToken);
    expectedSha256 = parseSha256Text(shaBuf.toString("utf8"));
  }

  const archiveBuf = await downloadBuffer(archiveUrl, githubToken);
  const actualSha256 = crypto.createHash("sha256").update(archiveBuf).digest("hex");
  if (expectedSha256 && actualSha256 !== expectedSha256) {
    throw new Error(`SHA-256 校验失败：期望 ${expectedSha256}，实际 ${actualSha256}`);
  }

  const incomingDir = path.join(targetRoot, ".incoming");
  const releasesDir = path.join(targetRoot, "releases");
  fs.mkdirSync(incomingDir, { recursive: true });
  fs.mkdirSync(releasesDir, { recursive: true });

  const safeTag = (tag || `v${version || Date.now()}`).replace(/[^0-9A-Za-z._-]/g, "_");
  const tempArchive = path.join(incomingDir, `starlink-web-${safeTag}.${process.pid}.tar.gz`);
  const stageDir = path.join(releasesDir, `${safeTag}.tmp.${process.pid}.${Date.now()}`);
  const finalDir = path.join(releasesDir, safeTag);

  fs.writeFileSync(tempArchive, archiveBuf);
  fs.mkdirSync(stageDir, { recursive: true });

  try {
    const tar = spawnSync("tar", ["-xzf", tempArchive, "-C", stageDir], { encoding: "utf8" });
    if (tar.status !== 0) {
      throw new Error(`解压 tar.gz 失败：${tar.stderr || tar.stdout || `exit ${tar.status}`}`);
    }
    if (!fs.existsSync(path.join(stageDir, "index.html"))) {
      throw new Error("压缩包缺少 index.html，已中止切换");
    }
    if (!fs.existsSync(path.join(stageDir, "version.json"))) {
      fs.writeFileSync(
        path.join(stageDir, "version.json"),
        `${JSON.stringify({ version, channel, builtAt: new Date().toISOString() }, null, 2)}\n`,
        "utf8",
      );
    }
    fs.rmSync(finalDir, { recursive: true, force: true });
    fs.renameSync(stageDir, finalDir);
    switchCurrentLinkAtomically(targetRoot, finalDir);
    pruneOldReleases(releasesDir, keepCount, safeTag);
  } finally {
    fs.rmSync(tempArchive, { force: true });
    if (fs.existsSync(stageDir)) fs.rmSync(stageDir, { recursive: true, force: true });
  }

  return {
    updated: true,
    version,
    tag: safeTag,
    sha256: actualSha256,
    currentDir,
    releaseDir: finalDir,
  };
}

function parseCliArgs(argv) {
  const out = {
    repo: process.env.NOVA_GH_REPO || "llyb120/nova-client",
    channel: process.env.NOVA_WEB_CHANNEL || "release",
    targetRoot: process.env.STARLINK_DEPLOY_PATH || "/var/www/starlink",
    githubToken: process.env.GITHUB_TOKEN || "",
    keepCount: DEFAULT_KEEP,
    force: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--repo" && argv[i + 1]) out.repo = argv[++i];
    else if (arg === "--channel" && argv[i + 1]) out.channel = argv[++i];
    else if ((arg === "--dir" || arg === "--target-root") && argv[i + 1]) out.targetRoot = argv[++i];
    else if (arg === "--token" && argv[i + 1]) out.githubToken = argv[++i];
    else if (arg === "--keep" && argv[i + 1]) out.keepCount = Number(argv[++i]);
    else if (arg === "--force") out.force = true;
  }
  return out;
}

if (process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url))) {
  const opts = parseCliArgs(process.argv.slice(2));
  syncStarlinkWebRelease(opts)
    .then((result) => {
      if (result.updated) {
        console.log(`[starlink-web-sync] 已更新至 ${result.tag} (${result.version}) -> ${result.currentDir}`);
      } else {
        console.log(`[starlink-web-sync] 无需更新 (${result.reason}${result.version ? `: ${result.version}` : ""})`);
      }
    })
    .catch((error) => {
      console.error(`[starlink-web-sync] 更新失败：${error instanceof Error ? error.message : String(error)}`);
      process.exit(1);
    });
}
