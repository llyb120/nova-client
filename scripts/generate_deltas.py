#!/usr/bin/env python3
"""Generate BSDIFF40 binary delta patches and update-manifest.json for Nova releases.

Supports both offline/local testing (`--prev-dir`) and GitHub Releases (`--github-repo`).
Uses the `nova-delta` Rust CLI to compute `BSDIFF40` patches between prior same-channel
executables and the newly built platform executables.
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from typing import Any

SCHEMA_VERSION = 1
ALGORITHM_BSDIFF40 = "bsdiff40"
MANIFEST_FILENAME = "update-manifest.json"
DEFAULT_MAX_PREV = 5
DEFAULT_MAX_RATIO = 0.85
DEFAULT_HTTP_TIMEOUT = 60
CHUNK_SIZE = 64 * 1024
MAX_GITHUB_PAGES = 5

ROOT = Path(__file__).resolve().parent.parent
VERSION_RE = re.compile(r"^\d+(?:\.\d+)+(?:[-+][0-9A-Za-z.-]+)?$")
LINK_NEXT_RE = re.compile(r'<([^>]+)>\s*;\s*rel="next"')


@dataclass(frozen=True)
class PlatformSpec:
    key: str
    asset_prefix: str
    exe_name: str


PLATFORMS: tuple[PlatformSpec, ...] = (
    PlatformSpec("windows-x86_64", "nova", "Nova.exe"),
    PlatformSpec("macos-aarch64", "nova-macos-aarch64", "Nova"),
    PlatformSpec("macos-x86_64", "nova-macos-x86_64", "Nova"),
    PlatformSpec("linux-x86_64", "nova-linux-x86_64", "Nova"),
    PlatformSpec("linux-aarch64", "nova-linux-aarch64", "Nova"),
)
PLATFORM_BY_KEY: dict[str, PlatformSpec] = {p.key: p for p in PLATFORMS}
PLATFORM_ZIP_PATTERNS: tuple[tuple[PlatformSpec, re.Pattern[str]], ...] = tuple(
    (
        spec,
        re.compile(
            rf"^{re.escape(spec.asset_prefix)}-(?P<version>\d+(?:\.\d+)+(?:[-+][0-9A-Za-z.-]+)?)\.zip$",
            re.IGNORECASE,
        ),
    )
    for spec in sorted(PLATFORMS, key=lambda item: len(item.asset_prefix), reverse=True)
)


@dataclass(frozen=True)
class PriorAssetSource:
    asset_name: str
    local_path: Path | None = None
    api_url: str = ""
    browser_download_url: str = ""


@dataclass
class PriorRelease:
    version: str
    tag: str
    published_at: str = ""
    assets: dict[str, PriorAssetSource] = field(default_factory=dict)


class DeltaGenerationError(RuntimeError):
    """Recoverable error raised when generating a single delta fails."""


def log_info(message: str) -> None:
    print(f"[INFO] {message}", file=sys.stderr)


def log_warn(message: str) -> None:
    print(f"[WARN] {message}", file=sys.stderr)


def normalize_version(raw: str) -> str:
    ver = raw.strip()
    if ver.startswith("dev-v") and len(ver) > 5 and ver[5].isdigit():
        ver = ver[5:]
    elif ver.startswith("v") and len(ver) > 1 and ver[1].isdigit():
        ver = ver[1:]
    return ver


def parse_version_key(version: str) -> tuple[tuple[int, ...], int, str]:
    """Return a sortable key for semver-like version strings (1.2.10 > 1.2.9, final > prerelease)."""
    main_part = version.split("+", 1)[0]
    if "-" in main_part:
        core, pre = main_part.split("-", 1)
        is_final = 0
    else:
        core, pre = main_part, ""
        is_final = 1
    nums = tuple(int(part) for part in core.split(".") if part.isdigit())
    return (nums, is_final, pre)


def zip_asset_name(spec: PlatformSpec, version: str) -> str:
    return f"{spec.asset_prefix}-{version}.zip"


def patch_asset_name(spec: PlatformSpec, from_version: str, to_version: str) -> str:
    return f"{spec.asset_prefix}-delta-{from_version}-to-{to_version}.patch"


def sha256_file(path: Path) -> tuple[str, int]:
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(CHUNK_SIZE)
            if not chunk:
                break
            digest.update(chunk)
            size += len(chunk)
    return digest.hexdigest(), size


def _safe_zip_parts(filename: str) -> list[str] | None:
    normalized = filename.replace("\\", "/")
    if not normalized or normalized.startswith("/") or normalized.endswith("/"):
        return None
    first = normalized.split("/", 1)[0]
    if ":" in first:
        return None
    parts = normalized.split("/")
    for part in parts:
        if part in ("", ".", ".."):
            return None
    return parts


def _is_zip_symlink(info: zipfile.ZipInfo) -> bool:
    mode = info.external_attr >> 16
    return stat.S_ISLNK(mode)


def select_exe_member(zf: zipfile.ZipFile, exe_name: str) -> zipfile.ZipInfo:
    """Safely locate the target executable inside a release zip.

    Matches `find_exe` in `src-tauri/src/updater.rs`:
    - Rejects unsafe entries (absolute paths, drive letters, path traversal, symlinks).
    - Prefers exact filename match (case-insensitive) at root, then single-nested, then deeper.
    - Falls back at root or single-nested depth to `.exe` on Windows or `Nova`/`nova` on Unix.
    """
    candidates: list[tuple[tuple[int, int, int, str], zipfile.ZipInfo]] = []
    target_lower = exe_name.lower()
    is_windows_exe = target_lower.endswith(".exe")

    for info in zf.infolist():
        if _is_zip_symlink(info):
            raise ValueError(f"Unsafe symlink entry in zip: {info.filename}")
        if info.is_dir():
            dir_name = info.filename.rstrip("/\\")
            if dir_name and _safe_zip_parts(dir_name) is None:
                raise ValueError(f"Unsafe path entry in zip: {info.filename}")
            continue
        parts = _safe_zip_parts(info.filename)
        if parts is None:
            raise ValueError(f"Unsafe path entry in zip: {info.filename}")
        base = parts[-1]
        if parts[0] == "__MACOSX" or base.startswith("._"):
            continue
        depth = len(parts) - 1
        base_lower = base.lower()
        if base_lower == target_lower:
            case_rank = 0 if base == exe_name else 1
            candidates.append(((0, depth, case_rank, info.filename), info))
        elif depth <= 1:
            if is_windows_exe and base_lower.endswith(".exe"):
                candidates.append(((1, depth, 0, info.filename), info))
            elif not is_windows_exe and base_lower == "nova":
                candidates.append(((1, depth, 0, info.filename), info))

    if not candidates:
        raise ValueError(f"Executable {exe_name!r} not found in zip")
    candidates.sort(key=lambda item: item[0])
    return candidates[0][1]


def extract_exe_from_zip(zip_path: Path, exe_name: str, dest_path: Path) -> tuple[str, int]:
    """Safely stream-extract the executable from `zip_path` into `dest_path`.

    Returns `(sha256_hex, size_bytes)` of the extracted executable.
    """
    dest_path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(zip_path, "r") as zf:
        member = select_exe_member(zf, exe_name)
        digest = hashlib.sha256()
        size = 0
        with zf.open(member, "r") as src, dest_path.open("wb") as dst:
            while True:
                chunk = src.read(CHUNK_SIZE)
                if not chunk:
                    break
                dst.write(chunk)
                digest.update(chunk)
                size += len(chunk)
    if size <= 0:
        dest_path.unlink(missing_ok=True)
        raise ValueError(f"Extracted executable {exe_name!r} is empty in {zip_path}")
    return digest.hexdigest(), size


def discover_current_assets(assets_dir: Path, version: str) -> dict[str, Path]:
    """Recursively locate newly built platform update zips for `version`."""
    if not assets_dir.is_dir():
        raise FileNotFoundError(f"Assets directory does not exist: {assets_dir}")

    expected_exact = {zip_asset_name(spec, version): spec.key for spec in PLATFORMS}
    expected_lower = {name.lower(): key for name, key in expected_exact.items()}

    found: dict[str, Path] = {}
    for candidate in sorted(assets_dir.rglob("*.zip")):
        if not candidate.is_file():
            continue
        key = expected_exact.get(candidate.name) or expected_lower.get(candidate.name.lower())
        if key is None:
            continue
        if key in found:
            log_warn(
                f"Duplicate zip for {key}: keeping {found[key]}, ignoring {candidate}"
            )
            continue
        found[key] = candidate

    return {spec.key: found[spec.key] for spec in PLATFORMS if spec.key in found}


def parse_platform_zip_filename(filename: str) -> tuple[PlatformSpec, str] | None:
    """Parse a release update zip filename into `(PlatformSpec, version)` if valid."""
    for spec, pattern in PLATFORM_ZIP_PATTERNS:
        match = pattern.match(filename)
        if match:
            return spec, match.group("version")
    return None


def discover_prior_releases_local(
    prev_dir: Path,
    target_version: str,
    max_prev: int,
) -> list[PriorRelease]:
    """Discover up to `max_prev` prior releases from a local directory tree."""
    if max_prev <= 0:
        return []
    if not prev_dir.is_dir():
        log_warn(f"Previous releases directory does not exist: {prev_dir}")
        return []

    by_version: dict[str, PriorRelease] = {}
    for candidate in sorted(prev_dir.rglob("*.zip")):
        if not candidate.is_file():
            continue
        parsed = parse_platform_zip_filename(candidate.name)
        if parsed is None:
            continue
        spec, ver = parsed
        if ver == target_version:
            continue
        rel = by_version.get(ver)
        if rel is None:
            rel = PriorRelease(version=ver, tag=f"v{ver}")
            by_version[ver] = rel
        if spec.key in rel.assets:
            log_warn(
                f"Duplicate prior zip for {spec.key} {ver}: keeping {rel.assets[spec.key].local_path}, ignoring {candidate}"
            )
            continue
        rel.assets[spec.key] = PriorAssetSource(
            asset_name=candidate.name,
            local_path=candidate,
        )

    ordered = sorted(
        by_version.values(),
        key=lambda rel: parse_version_key(rel.version),
        reverse=True,
    )
    return ordered[:max_prev]


class _CrossOriginAuthStripRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Strip GitHub API auth headers when redirecting to external CDN hosts."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        new_req = super().redirect_request(req, fp, code, msg, headers, newurl)
        if new_req is None:
            return None
        old_host = urllib.parse.urlsplit(req.full_url).netloc.lower()
        new_host = urllib.parse.urlsplit(new_req.full_url).netloc.lower()
        if old_host != new_host:
            for header_name in ("Authorization", "Accept", "X-GitHub-Api-Version"):
                for hdr_dict in (new_req.headers, new_req.unredirected_hdrs):
                    for existing in list(hdr_dict.keys()):
                        if existing.lower() == header_name.lower():
                            hdr_dict.pop(existing, None)
        return new_req


def _build_http_opener() -> urllib.request.OpenerDirector:
    return urllib.request.build_opener(_CrossOriginAuthStripRedirectHandler())


def _github_token() -> str:
    return (os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN") or "").strip()


def _github_api_headers(token: str, accept: str = "application/vnd.github+json") -> dict[str, str]:
    headers = {
        "Accept": accept,
        "User-Agent": "nova-delta-generator",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    if token:
        headers["Authorization"] = f"Bearer {token}"
    return headers


# Linux/macOS 迟到产物发布在独立 Release（如 linux-v1.2.3），旧版统一 Release 仍作兼容基线。
PLATFORM_RELEASE_PREFIXES = ("linux-", "macos-")


def _parse_release_tag(tag: str, channel: str) -> tuple[str, str] | None:
    """Return `(platform_prefix, version)` for a same-channel tag; empty prefix is the legacy unified tag."""
    tag = tag.strip()
    base = {"release": "v", "develop": "dev-v"}.get(channel)
    if base is None:
        return None
    platform = next((p for p in PLATFORM_RELEASE_PREFIXES if tag.startswith(p)), "")
    rest = tag[len(platform) :]
    if not rest.startswith(base):
        return None
    version = rest[len(base) :]
    if not VERSION_RE.match(version):
        return None
    return platform, version


def match_channel_release(release: dict[str, Any], channel: str, target_version: str) -> str | None:
    """Return release version if `release` is a published non-draft same-channel prior release."""
    if release.get("draft"):
        return None
    is_prerelease = bool(release.get("prerelease", False))
    if (channel == "develop") != is_prerelease:
        return None
    parsed = _parse_release_tag(str(release.get("tag_name") or ""), channel)
    if parsed is None:
        return None
    _, version = parsed
    if parse_version_key(version) >= parse_version_key(target_version):
        return None
    return version


def _parse_next_link(link_header: str | None) -> str | None:
    if not link_header:
        return None
    match = LINK_NEXT_RE.search(link_header)
    return match.group(1) if match else None


def discover_prior_releases_github(
    github_repo: str,
    channel: str,
    target_version: str,
    max_prev: int,
    *,
    api_base: str | None = None,
    timeout: int = DEFAULT_HTTP_TIMEOUT,
    opener: urllib.request.OpenerDirector | None = None,
    platform_keys: set[str] | None = None,
) -> list[PriorRelease]:
    """Discover up to `max_prev` recent published same-channel releases via GitHub REST API.

    Same-version platform Releases (linux-/macos-) are merged per platform key; a dedicated
    platform Release wins over the legacy unified Release for the same key and version.
    """
    if max_prev <= 0:
        return []

    base = (api_base or os.environ.get("GITHUB_API_URL") or "https://api.github.com").rstrip("/")
    token = _github_token()
    http = opener or _build_http_opener()
    next_url: str | None = f"{base}/repos/{github_repo}/releases?per_page=100"

    matched: dict[str, PriorRelease] = {}
    dedicated_keys: dict[str, set[str]] = {}
    pages_fetched = 0

    while next_url and pages_fetched < MAX_GITHUB_PAGES:
        pages_fetched += 1
        req = urllib.request.Request(next_url, headers=_github_api_headers(token))
        with http.open(req, timeout=timeout) as resp:
            payload = json.loads(resp.read().decode("utf-8"))
            link_header = resp.headers.get("Link") if getattr(resp, "headers", None) else None

        if not isinstance(payload, list):
            raise ValueError("Unexpected GitHub releases API response (expected JSON list)")

        for rel in payload:
            if not isinstance(rel, dict):
                continue
            if rel.get("draft"):
                continue
            if (channel == "develop") != bool(rel.get("prerelease", False)):
                continue
            parsed = _parse_release_tag(str(rel.get("tag_name") or ""), channel)
            if parsed is None or match_channel_release(rel, channel, target_version) is None:
                continue
            tag_platform, version = parsed
            dedicated = bool(tag_platform)

            expected_assets = {
                zip_asset_name(spec, version).lower(): spec.key for spec in PLATFORMS
            }
            prior_assets: dict[str, PriorAssetSource] = {}
            for asset in rel.get("assets") or []:
                if not isinstance(asset, dict):
                    continue
                name = str(asset.get("name") or "")
                key = expected_assets.get(name.lower())
                if key is None:
                    continue
                if tag_platform and not key.startswith(tag_platform):
                    continue
                if not dedicated and key in dedicated_keys.get(version, set()):
                    continue
                if key in prior_assets:
                    continue
                api_url = str(asset.get("url") or "")
                browser_url = str(asset.get("browser_download_url") or "")
                if not api_url and not browser_url:
                    continue
                prior_assets[key] = PriorAssetSource(
                    asset_name=name,
                    api_url=api_url,
                    browser_download_url=browser_url,
                )
            if not prior_assets:
                continue

            published_at = str(rel.get("published_at") or rel.get("created_at") or "")
            target = matched.setdefault(
                version, PriorRelease(version=version, tag=str(rel.get("tag_name") or ""))
            )
            owned = dedicated_keys.setdefault(version, set())
            if dedicated:
                target.tag = str(rel.get("tag_name") or "")
            for key, src in prior_assets.items():
                # 同版本同架构优先平台专属 Release；旧统一 Release 仅补齐专属 Release 未覆盖的架构。
                if dedicated:
                    owned.add(key)
                target.assets[key] = src
            if published_at > target.published_at:
                target.published_at = published_at

        next_url = _parse_next_link(link_header)

    wanted = platform_keys or {spec.key for spec in PLATFORMS}
    ordered = sorted(matched.values(), key=lambda rel: parse_version_key(rel.version), reverse=True)
    result: list[PriorRelease] = []
    counts: dict[str, int] = {}
    for rel in ordered:
        assets = {
            key: src
            for key, src in rel.assets.items()
            if key in wanted and counts.get(key, 0) < max_prev
        }
        if not assets:
            continue
        for key in assets:
            counts[key] = counts.get(key, 0) + 1
        result.append(
            PriorRelease(
                version=rel.version,
                tag=rel.tag,
                published_at=rel.published_at,
                assets=assets,
            )
        )
    return result


def download_prior_asset(
    source: PriorAssetSource,
    dest_path: Path,
    *,
    timeout: int = DEFAULT_HTTP_TIMEOUT,
    opener: urllib.request.OpenerDirector | None = None,
) -> Path:
    """Download a prior release zip asset to `dest_path`, returning `dest_path`."""
    if source.local_path is not None:
        return source.local_path

    token = _github_token()
    http = opener or _build_http_opener()
    attempts: list[tuple[str, dict[str, str]]] = []
    if token and source.api_url:
        attempts.append((source.api_url, _github_api_headers(token, accept="application/octet-stream")))
    if source.browser_download_url:
        attempts.append((source.browser_download_url, {"User-Agent": "nova-delta-generator"}))
    if not token and source.api_url:
        attempts.append((source.api_url, _github_api_headers("", accept="application/octet-stream")))

    if not attempts:
        raise RuntimeError(f"No download URL available for asset {source.asset_name}")

    dest_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = dest_path.with_name(f".{dest_path.name}.part")
    last_error: Exception | None = None

    for url, headers in attempts:
        try:
            req = urllib.request.Request(url, headers=headers)
            with http.open(req, timeout=timeout) as resp, tmp_path.open("wb") as out:
                while True:
                    chunk = resp.read(CHUNK_SIZE)
                    if not chunk:
                        break
                    out.write(chunk)
            os.replace(tmp_path, dest_path)
            return dest_path
        except Exception as exc:
            last_error = exc
            tmp_path.unlink(missing_ok=True)

    raise RuntimeError(f"Failed to download {source.asset_name}: {last_error}") from last_error


def resolve_delta_bin(explicit: str | None) -> Path | None:
    if explicit:
        return Path(explicit)
    exe_suffix = ".exe" if os.name == "nt" else ""
    candidates: list[Path] = []
    cargo_target_dir = (os.environ.get("CARGO_TARGET_DIR") or "").strip()
    if cargo_target_dir:
        candidates.append(Path(cargo_target_dir) / "release" / f"nova-delta{exe_suffix}")
    candidates.append(
        ROOT / "crates" / "nova-delta" / "target" / "release" / f"nova-delta{exe_suffix}"
    )
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    on_path = shutil.which("nova-delta")
    return Path(on_path) if on_path else candidates[-1]


def run_nova_delta_diff(
    delta_bin: Path,
    old_exe: Path,
    new_exe: Path,
    tmp_patch_path: Path,
    *,
    expected_from_sha256: str,
    expected_to_sha256: str,
    expected_to_size: int,
) -> dict[str, Any]:
    """Run `nova-delta diff --json` and verify returned metadata against actual files."""
    if not delta_bin.is_file():
        raise DeltaGenerationError(f"nova-delta binary not found: {delta_bin}")

    cmd = [
        str(delta_bin),
        "diff",
        "--old",
        str(old_exe),
        "--new",
        str(new_exe),
        "--out",
        str(tmp_patch_path),
        "--json",
    ]
    try:
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
    except OSError as exc:
        raise DeltaGenerationError(f"Failed to execute {delta_bin}: {exc}") from exc

    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip()
        raise DeltaGenerationError(f"nova-delta diff exited {proc.returncode}: {detail}")

    stdout = proc.stdout.strip()
    try:
        meta = json.loads(stdout)
    except json.JSONDecodeError as exc:
        raise DeltaGenerationError(f"Invalid JSON from nova-delta diff: {exc} (output={stdout!r})") from exc

    if not isinstance(meta, dict):
        raise DeltaGenerationError("nova-delta diff JSON output must be an object")

    algorithm = str(meta.get("algorithm") or "").strip()
    if algorithm != ALGORITHM_BSDIFF40:
        raise DeltaGenerationError(f"Unexpected delta algorithm: {algorithm!r}")

    try:
        from_sha = str(meta["fromSha256"]).strip().lower()
        to_sha = str(meta["toSha256"]).strip().lower()
        patch_sha = str(meta["patchSha256"]).strip().lower()
        to_size = int(meta["toSize"])
        patch_size = int(meta["patchSize"])
    except (KeyError, TypeError, ValueError) as exc:
        raise DeltaGenerationError(f"Incomplete nova-delta diff JSON metadata: {exc}") from exc

    if from_sha != expected_from_sha256.lower():
        raise DeltaGenerationError(
            f"fromSha256 mismatch: expected {expected_from_sha256}, got {from_sha}"
        )
    if to_sha != expected_to_sha256.lower():
        raise DeltaGenerationError(
            f"toSha256 mismatch: expected {expected_to_sha256}, got {to_sha}"
        )
    if to_size != expected_to_size:
        raise DeltaGenerationError(
            f"toSize mismatch: expected {expected_to_size}, got {to_size}"
        )
    if not tmp_patch_path.is_file():
        raise DeltaGenerationError(f"Patch file was not created: {tmp_patch_path}")

    actual_patch_sha, actual_patch_size = sha256_file(tmp_patch_path)
    if actual_patch_size <= 0:
        raise DeltaGenerationError("Generated patch file is empty")
    if actual_patch_size != patch_size:
        raise DeltaGenerationError(
            f"patchSize mismatch: reported {patch_size}, actual {actual_patch_size}"
        )
    if actual_patch_sha != patch_sha:
        raise DeltaGenerationError(
            f"patchSha256 mismatch: reported {patch_sha}, actual {actual_patch_sha}"
        )

    return {
        "fromSha256": from_sha,
        "toSha256": to_sha,
        "toSize": to_size,
        "patchSha256": patch_sha,
        "patchSize": patch_size,
        "algorithm": algorithm,
    }


def _generate_platform_entry(
    spec: PlatformSpec,
    new_zip: Path,
    version: str,
    prior_zips: list[tuple[str, Path]],
    out_dir: Path,
    work_dir: Path,
    delta_bin: Path | None,
    max_ratio: float,
) -> dict[str, Any]:
    zip_sha, zip_size = sha256_file(new_zip)
    platform_work = work_dir / spec.key
    new_exe_path = platform_work / "new" / spec.exe_name
    new_exe_sha, new_exe_size = extract_exe_from_zip(new_zip, spec.exe_name, new_exe_path)

    deltas: list[dict[str, Any]] = []
    seen_from_sha256: set[str] = set()

    for from_version, old_zip in prior_zips:
        old_work = platform_work / f"from-{from_version}"
        old_exe_path = old_work / spec.exe_name
        tmp_patch_path = old_work / "candidate.patch"
        try:
            old_exe_sha, _ = extract_exe_from_zip(old_zip, spec.exe_name, old_exe_path)
        except Exception as exc:
            log_warn(f"[{spec.key}] Failed to extract {from_version} from {old_zip}: {exc}")
            continue

        if old_exe_sha in seen_from_sha256:
            log_info(
                f"[{spec.key}] Skipping {from_version}: duplicate exe sha256 ({old_exe_sha[:12]}...)"
            )
            continue

        if delta_bin is None:
            log_warn(f"[{spec.key}] Skipping delta from {from_version}: no delta binary configured")
            continue

        try:
            meta = run_nova_delta_diff(
                delta_bin,
                old_exe_path,
                new_exe_path,
                tmp_patch_path,
                expected_from_sha256=old_exe_sha,
                expected_to_sha256=new_exe_sha,
                expected_to_size=new_exe_size,
            )
        except DeltaGenerationError as exc:
            log_warn(f"[{spec.key}] Failed to generate delta {from_version} -> {version}: {exc}")
            tmp_patch_path.unlink(missing_ok=True)
            continue

        patch_size = meta["patchSize"]
        if zip_size <= 0 or patch_size >= max_ratio * zip_size:
            ratio_pct = (patch_size / zip_size * 100.0) if zip_size > 0 else 100.0
            log_info(
                f"[{spec.key}] Skipping delta {from_version} -> {version}: "
                f"patch {patch_size} B ({ratio_pct:.1f}% of full zip {zip_size} B >= {max_ratio * 100:.1f}%)"
            )
            tmp_patch_path.unlink(missing_ok=True)
            continue

        asset_name = patch_asset_name(spec, from_version, version)
        final_patch_path = out_dir / asset_name
        staged_out_patch = out_dir / f".{asset_name}.tmp"
        try:
            shutil.copyfile(tmp_patch_path, staged_out_patch)
            os.replace(staged_out_patch, final_patch_path)
        except OSError as exc:
            log_warn(f"[{spec.key}] Failed to write patch {final_patch_path}: {exc}")
            staged_out_patch.unlink(missing_ok=True)
            continue
        finally:
            tmp_patch_path.unlink(missing_ok=True)

        seen_from_sha256.add(old_exe_sha)
        deltas.append(
            {
                "fromVersion": from_version,
                "fromSha256": meta["fromSha256"],
                "toSha256": meta["toSha256"],
                "toSize": meta["toSize"],
                "asset": asset_name,
                "size": patch_size,
                "sha256": meta["patchSha256"],
            }
        )
        saved_pct = (1.0 - patch_size / zip_size) * 100.0 if zip_size > 0 else 0.0
        log_info(
            f"[{spec.key}] Generated {asset_name}: {patch_size} B "
            f"(full zip {zip_size} B, saved {saved_pct:.1f}%)"
        )

    return {
        "assetPrefix": spec.asset_prefix,
        "exeName": spec.exe_name,
        "full": {
            "asset": zip_asset_name(spec, version),
            "size": zip_size,
            "sha256": zip_sha,
            "exeSize": new_exe_size,
            "exeSha256": new_exe_sha,
        },
        "deltas": deltas,
    }


def _load_merge_manifest_platforms(
    merge_manifest: Path | None,
    normalized_version: str,
    channel: str,
) -> dict[str, Any]:
    if merge_manifest is None or not merge_manifest.is_file():
        return {}
    try:
        existing = json.loads(merge_manifest.read_text(encoding="utf-8"))
    except Exception as exc:
        log_warn(f"Failed to read merge manifest {merge_manifest}: {exc}")
        return {}
    if not isinstance(existing, dict):
        return {}
    if (
        existing.get("schemaVersion") != SCHEMA_VERSION
        or normalize_version(str(existing.get("version") or "")) != normalized_version
        or existing.get("channel") != channel
    ):
        log_warn(
            f"Ignoring merge manifest {merge_manifest} (mismatched version/channel: "
            f"got {existing.get('channel')!r} v{existing.get('version')!r}, "
            f"expected {channel!r} v{normalized_version!r})"
        )
        return {}
    platforms = existing.get("platforms")
    return dict(platforms) if isinstance(platforms, dict) else {}


def generate_deltas(
    *,
    version: str,
    channel: str,
    assets_dir: Path,
    out_dir: Path,
    delta_bin: Path | None = None,
    max_prev: int = DEFAULT_MAX_PREV,
    max_ratio: float = DEFAULT_MAX_RATIO,
    prev_dir: Path | None = None,
    github_repo: str | None = None,
    merge_manifest: Path | None = None,
    jobs: int = 1,
    api_base: str | None = None,
    opener: urllib.request.OpenerDirector | None = None,
) -> dict[str, Any]:
    """Generate delta patches and write `update-manifest.json` into `out_dir`."""
    normalized_version = normalize_version(version)
    if not normalized_version:
        raise ValueError("Target version must not be empty")
    if channel not in ("release", "develop"):
        raise ValueError(f"Unsupported channel: {channel!r}")
    if max_prev < 0:
        raise ValueError(f"max_prev must be >= 0, got {max_prev}")
    if max_ratio <= 0.0 or max_ratio > 1.0:
        raise ValueError(f"max_ratio must be in (0, 1], got {max_ratio}")
    if prev_dir is not None and github_repo:
        raise ValueError("Specify at most one of prev_dir or github_repo")

    current_assets = discover_current_assets(assets_dir, normalized_version)
    if not current_assets:
        log_warn(f"No platform update zips found for version {normalized_version} in {assets_dir}")

    prior_releases: list[PriorRelease] = []
    if max_prev > 0 and current_assets:
        if prev_dir is not None:
            prior_releases = discover_prior_releases_local(prev_dir, normalized_version, max_prev)
        elif github_repo:
            try:
                prior_releases = discover_prior_releases_github(
                    github_repo,
                    channel,
                    normalized_version,
                    max_prev,
                    api_base=api_base,
                    opener=opener,
                    platform_keys=set(current_assets),
                )
            except Exception as exc:
                log_warn(
                    f"Failed to list prior releases from GitHub ({github_repo}): {exc}. "
                    "Continuing with full-only manifest."
                )
                prior_releases = []

    log_info(
        f"Generating deltas for {channel} v{normalized_version}: "
        f"{len(current_assets)} platform(s), {len(prior_releases)} prior release(s)"
    )

    out_dir.mkdir(parents=True, exist_ok=True)
    platforms_manifest: dict[str, Any] = _load_merge_manifest_platforms(
        merge_manifest, normalized_version, channel
    )

    with tempfile.TemporaryDirectory(prefix="nova-deltas-") as temp_root_str:
        temp_root = Path(temp_root_str)
        downloads_dir = temp_root / "downloads"
        work_dir = temp_root / "work"

        # Resolve/download prior zips sequentially (keeps network access predictable and easy to audit).
        prior_zips_by_platform: dict[str, list[tuple[str, Path]]] = {
            key: [] for key in current_assets
        }
        for rel in prior_releases:
            for key in current_assets:
                src = rel.assets.get(key)
                if src is None:
                    continue
                if src.local_path is not None:
                    prior_zips_by_platform[key].append((rel.version, src.local_path))
                    continue
                dest_zip = downloads_dir / rel.version / src.asset_name
                try:
                    downloaded = download_prior_asset(src, dest_zip, opener=opener)
                    prior_zips_by_platform[key].append((rel.version, downloaded))
                except Exception as exc:
                    log_warn(
                        f"[{key}] Failed to download prior release {rel.version} ({src.asset_name}): {exc}"
                    )

        worker_count = max(1, min(int(jobs), max(1, len(current_assets))))
        if worker_count == 1 or len(current_assets) <= 1:
            for key, new_zip in current_assets.items():
                platforms_manifest[key] = _generate_platform_entry(
                    PLATFORM_BY_KEY[key],
                    new_zip,
                    normalized_version,
                    prior_zips_by_platform[key],
                    out_dir,
                    work_dir,
                    delta_bin,
                    max_ratio,
                )
        else:
            with ThreadPoolExecutor(max_workers=worker_count) as pool:
                futures = {
                    key: pool.submit(
                        _generate_platform_entry,
                        PLATFORM_BY_KEY[key],
                        new_zip,
                        normalized_version,
                        prior_zips_by_platform[key],
                        out_dir,
                        work_dir,
                        delta_bin,
                        max_ratio,
                    )
                    for key, new_zip in current_assets.items()
                }
                for key in current_assets:
                    platforms_manifest[key] = futures[key].result()

    manifest: dict[str, Any] = {
        "schemaVersion": SCHEMA_VERSION,
        "version": normalized_version,
        "channel": channel,
        "algorithm": ALGORITHM_BSDIFF40,
        "platforms": platforms_manifest,
    }

    manifest_path = out_dir / MANIFEST_FILENAME
    tmp_manifest_path = out_dir / f".{MANIFEST_FILENAME}.tmp"
    tmp_manifest_path.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    os.replace(tmp_manifest_path, manifest_path)
    log_info(f"Wrote {manifest_path}")
    return manifest


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Generate BSDIFF40 delta patches and update-manifest.json for Nova releases."
    )
    parser.add_argument("--version", required=True, help="Target release version (e.g. 1.2.5)")
    parser.add_argument(
        "--channel",
        required=True,
        choices=("release", "develop"),
        help="Release channel ('release' or 'develop')",
    )
    parser.add_argument(
        "--assets-dir",
        required=True,
        type=Path,
        help="Directory containing newly built platform .zip assets (searched recursively)",
    )
    parser.add_argument(
        "--out-dir",
        required=True,
        type=Path,
        help="Directory to write generated .patch files and update-manifest.json",
    )
    parser.add_argument(
        "--delta-bin",
        default=None,
        help="Path to the nova-delta CLI binary (auto-detected if omitted)",
    )
    parser.add_argument(
        "--max-prev",
        type=int,
        default=DEFAULT_MAX_PREV,
        help=f"Maximum number of recent prior same-channel releases to diff against (default: {DEFAULT_MAX_PREV})",
    )
    parser.add_argument(
        "--max-ratio",
        type=float,
        default=DEFAULT_MAX_RATIO,
        help=f"Skip patch if patch_size >= max_ratio * full_zip_size (default: {DEFAULT_MAX_RATIO})",
    )
    parser.add_argument(
        "--merge-manifest",
        type=Path,
        default=None,
        help="Optional existing update-manifest.json for the same version/channel whose platforms entries will be preserved and merged",
    )
    parser.add_argument(
        "--jobs",
        type=int,
        default=1,
        help="Number of platforms to diff in parallel (default: 1)",
    )
    source_group = parser.add_mutually_exclusive_group()
    source_group.add_argument(
        "--prev-dir",
        type=Path,
        default=None,
        help="Local directory containing previous release .zip files (offline/testing mode)",
    )
    source_group.add_argument(
        "--github-repo",
        default=None,
        help="GitHub repository '<owner>/<repo>' to fetch prior same-channel releases from",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    delta_bin = resolve_delta_bin(args.delta_bin)
    generate_deltas(
        version=args.version,
        channel=args.channel,
        assets_dir=args.assets_dir,
        out_dir=args.out_dir,
        delta_bin=delta_bin,
        max_prev=args.max_prev,
        max_ratio=args.max_ratio,
        prev_dir=args.prev_dir,
        github_repo=args.github_repo,
        merge_manifest=args.merge_manifest,
        jobs=args.jobs,
    )
    return 0


if __name__ == "__main__":
    try:
        sys.stdout.reconfigure(encoding="utf-8")
        sys.stderr.reconfigure(encoding="utf-8")
    except Exception:
        pass
    raise SystemExit(main())
