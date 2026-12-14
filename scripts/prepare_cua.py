"""Build a single-executable Nova with an offline Cua Driver payload from our fork.

Resolution order (build-time only; runtime is 100% offline):
1. `NOVA_CUA_ARCHIVE` env var: explicit local prebuilt archive override.
2. Strict pinned mode (when `DIGESTS[target]` is populated): download exact `RELEASE_TAG`
   from `FORK_REPO` with SHA-256 verification (cached under `target/cua-fork-cache/<commit>/`).
3. Auto-latest release mode (default when `DIGESTS` is empty):
   - Local dev reuses cached archive under `target/cua-fork-cache/` with ZERO network calls.
   - Clean builds (e.g. CI) or explicit `NOVA_CUA_REFRESH=1` fetch the latest prebuilt release
     from `https://github.com/llyb120/cua/releases/latest/download/` (no GitHub API rate limits),
     verifying the archive against the release's `release-meta.json` / `SHA256SUMS.txt`.
   - Falls back to local cache or sparse-checkout Cargo build at `FORK_COMMIT` if offline or
     no release exists yet.
"""
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.error
import urllib.request
import zipfile

FORK_REPO = "https://github.com/llyb120/cua"
VERSION = "0.75.4"
FORK_COMMIT = "b9029bd83eb21dabc370d11da78316cdc04104a5"
# Optional strict release pinning. Leave RELEASE_TAG = None and DIGESTS = {} to auto-fetch
# the latest prebuilt GitHub Release from FORK_REPO during clean builds / NOVA_CUA_REFRESH=1.
RELEASE_TAG: str | None = None
SPARSE_PATHS = ["libs/cua-driver", "libs/cua/crates", "libs/cua/skills", "libs/images"]
DIGESTS: dict[str, str] = {}


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def valid(path: Path, expected: str | None) -> bool:
    if not path.is_file():
        return False
    if not expected:
        return path.stat().st_size > 0
    return sha256_file(path) == expected


def find_target_root(out: Path) -> Path:
    for parent in out.parents:
        if parent.name == "target":
            return parent
    return out


def run(cmd: list[str], cwd: Path | None = None, env: dict[str, str] | None = None) -> None:
    subprocess.run(cmd, cwd=str(cwd) if cwd else None, env=env, check=True)


def http_get_text(url: str, timeout: int = 30) -> str:
    req = urllib.request.Request(url, headers={"User-Agent": "nova-prepare-cua/1"})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return resp.read().decode("utf-8")


def http_download(url: str, dest: Path, expected_sha: str | None, timeout: int = 180) -> None:
    dest.parent.mkdir(parents=True, exist_ok=True)
    req = urllib.request.Request(url, headers={"User-Agent": "nova-prepare-cua/1"})
    with tempfile.TemporaryDirectory(dir=dest.parent) as tmp:
        staged = Path(tmp) / dest.name
        with urllib.request.urlopen(req, timeout=timeout) as response, staged.open("wb") as out_f:
            shutil.copyfileobj(response, out_f)
        if not valid(staged, expected_sha):
            raise ValueError(f"SHA-256 mismatch for {url}")
        staged.replace(dest)


def parse_sha256sums_for_target(text: str, target: str) -> tuple[str, str, str] | None:
    """Parse `(version, filename, sha256)` for `target` from standard SHA256SUMS.txt."""
    pattern = re.compile(
        rf"^([0-9a-fA-F]{{64}})\s+\*?(cua-driver-rs-([^-]+)-{re.escape(target)}-binary\.(?:zip|tar\.gz))$"
    )
    for line in text.splitlines():
        m = pattern.match(line.strip())
        if m:
            return m.group(3), m.group(2), m.group(1).lower()
    return None


def resolve_latest_release(target: str) -> dict[str, str] | None:
    """Fetch latest prebuilt release metadata via GitHub's rate-limit-free releases/latest/download."""
    base = f"{FORK_REPO}/releases/latest/download"
    # Preferred: structured release-meta.json emitted by nova-cua-driver-release.yml.
    try:
        meta = json.loads(http_get_text(f"{base}/release-meta.json"))
        asset = meta.get("assets", {}).get(target)
        if isinstance(asset, dict) and asset.get("file") and asset.get("sha256"):
            tag = str(meta.get("tag") or "latest")
            url = (
                f"{FORK_REPO}/releases/download/{tag}/{asset['file']}"
                if tag != "latest"
                else f"{base}/{asset['file']}"
            )
            return {
                "version": str(meta["version"]),
                "commit": str(meta.get("commit") or asset["sha256"][:12]),
                "tag": tag,
                "file": str(asset["file"]),
                "sha256": str(asset["sha256"]).lower(),
                "url": url,
            }
    except Exception:
        pass

    # Fallback: plain SHA256SUMS.txt (supports releases uploaded before release-meta.json existed).
    try:
        sums_text = http_get_text(f"{base}/SHA256SUMS.txt")
        parsed = parse_sha256sums_for_target(sums_text, target)
        if parsed:
            ver, fname, sha = parsed
            return {
                "version": ver,
                "commit": sha[:12],
                "tag": "latest",
                "file": fname,
                "sha256": sha,
                "url": f"{base}/{fname}",
            }
    except Exception:
        pass
    return None


def load_cached_latest(latest_dir: Path, target: str) -> tuple[Path, str, str] | None:
    state_path = latest_dir / f"state-{target}.json"
    if not state_path.is_file():
        return None
    try:
        state = json.loads(state_path.read_text(encoding="utf-8"))
        archive = latest_dir / state["file"]
        if valid(archive, state.get("sha256")):
            return archive, str(state["version"]), str(state["commit"])
    except Exception:
        return None
    return None


def save_cached_latest(latest_dir: Path, target: str, info: dict[str, str], archive: Path) -> None:
    state_path = latest_dir / f"state-{target}.json"
    state_path.write_text(
        json.dumps(
            {
                "version": info["version"],
                "commit": info["commit"],
                "tag": info["tag"],
                "file": archive.name,
                "sha256": info["sha256"],
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )


def detect_matching_stable_toolchain(rust_dir: Path) -> str | None:
    """Avoid stalling rustup on a duplicate channel download when `stable` already matches."""
    if os.environ.get("RUSTUP_TOOLCHAIN"):
        return None
    tc = rust_dir / "rust-toolchain.toml"
    if not tc.is_file():
        return None
    match = re.search(r'channel\s*=\s*"([^"]+)"', tc.read_text(encoding="utf-8"))
    if not match:
        return None
    wanted = match.group(1).strip()
    try:
        out = subprocess.check_output(
            ["rustc", "+stable", "--version"],
            stderr=subprocess.DEVNULL,
            text=True,
            timeout=10,
        )
    except Exception:
        return None
    if f"rustc {wanted} " in out or out.startswith(f"rustc {wanted}("):
        return "stable"
    return None


def build_from_fork(cache_dir: Path, target_root: Path, system: str, archive: Path, names: list[str]) -> None:
    src_env = os.environ.get("NOVA_CUA_SRC")
    if src_env:
        repo_dir = Path(src_env)
    else:
        repo_dir = cache_dir / "src"
        if not (repo_dir / ".git").exists():
            if repo_dir.exists():
                shutil.rmtree(repo_dir)
            repo_dir.parent.mkdir(parents=True, exist_ok=True)
            run([
                "git",
                "clone",
                "-c",
                "core.longpaths=true",
                "--filter=blob:none",
                "--no-checkout",
                "--depth",
                "1",
                f"{FORK_REPO}.git",
                str(repo_dir),
            ])
            run(["git", "sparse-checkout", "set", "--cone", *SPARSE_PATHS], cwd=repo_dir)
        head = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=str(repo_dir),
            capture_output=True,
            text=True,
        )
        if head.returncode != 0 or head.stdout.strip() != FORK_COMMIT:
            run(["git", "fetch", "--depth", "1", "origin", FORK_COMMIT], cwd=repo_dir)
            run(["git", "checkout", "--detach", FORK_COMMIT], cwd=repo_dir)

    rust_dir = repo_dir / "libs" / "cua-driver" / "rust"
    if not (rust_dir / "Cargo.toml").is_file():
        raise FileNotFoundError(f"Missing Cua Driver Cargo workspace at {rust_dir}")

    env = os.environ.copy()
    # Keep Cargo target dir inside an ASCII workspace target path (MinGW dlltool rejects non-ASCII paths).
    build_target = target_root / "cua-fork-build"
    env["CARGO_TARGET_DIR"] = str(build_target)
    if stable := detect_matching_stable_toolchain(rust_dir):
        env["RUSTUP_TOOLCHAIN"] = stable

    cmd = ["cargo", "build", "--locked", "-p", "cua-driver"]
    if system == "windows":
        cmd.extend(["-p", "cua-driver-uia"])
    cmd.append("--release")
    if system == "linux":
        cmd.extend(["--features", "cua-driver/portal-input"])
    run(cmd, cwd=rust_dir, env=env)

    release_dir = build_target / "release"
    archive.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=archive.parent) as tmp:
        staged = Path(tmp) / archive.name
        if system == "windows":
            with zipfile.ZipFile(staged, "w", compression=zipfile.ZIP_DEFLATED) as zf:
                for name in names:
                    bin_path = release_dir / name
                    if not bin_path.is_file():
                        raise FileNotFoundError(f"Built binary missing: {bin_path}")
                    zf.write(bin_path, arcname=name)
        else:
            with tarfile.open(staged, "w:gz") as tf:
                for name in names:
                    bin_path = release_dir / name
                    if not bin_path.is_file():
                        raise FileNotFoundError(f"Built binary missing: {bin_path}")
                    tf.add(bin_path, arcname=name)
        staged.replace(archive)


def prepare(out: Path, system: str, arch: str) -> None:
    target = "darwin-universal" if system == "macos" else f"{system}-{'arm64' if arch == 'aarch64' else arch}"
    digest = DIGESTS.get(target)
    windows = system == "windows"
    suffix = "zip" if windows else "tar.gz"
    asset = f"cua-driver-rs-{VERSION}-{target}-binary.{suffix}"
    names = ["cua-driver.exe", "cua-driver-uia.exe"] if windows else ["cua-driver"]
    out.mkdir(parents=True, exist_ok=True)

    target_root = find_target_root(out)
    pinned_cache_dir = target_root / "cua-fork-cache" / FORK_COMMIT
    latest_cache_dir = target_root / "cua-fork-cache" / "latest"
    pinned_cache_dir.mkdir(parents=True, exist_ok=True)
    latest_cache_dir.mkdir(parents=True, exist_ok=True)

    refresh = os.environ.get("NOVA_CUA_REFRESH", "").strip().lower() in {"1", "true", "yes"}
    source = os.environ.get("NOVA_CUA_ARCHIVE")

    resolved_version = VERSION
    resolved_commit = FORK_COMMIT
    archive: Path | None = None

    if source:
        candidate = Path(source)
        if not valid(candidate, digest):
            raise ValueError(f"Invalid NOVA_CUA_ARCHIVE for {asset}: {candidate}")
        archive = candidate
    elif digest:
        # Strict pinned release mode.
        candidate = pinned_cache_dir / asset
        if not valid(candidate, digest):
            tag = RELEASE_TAG or f"nova-cua-v{VERSION}-{FORK_COMMIT[:8]}"
            http_download(f"{FORK_REPO}/releases/download/{tag}/{asset}", candidate, digest)
        archive = candidate
    else:
        # Auto-latest prebuilt release mode (offline-friendly for daily local dev).
        cached_latest = load_cached_latest(latest_cache_dir, target)
        cached_pinned = pinned_cache_dir / asset
        if not refresh and cached_latest is not None:
            archive, resolved_version, resolved_commit = cached_latest
        elif not refresh and valid(cached_pinned, None):
            archive = cached_pinned
        else:
            info = resolve_latest_release(target)
            if info is not None:
                dest = latest_cache_dir / info["file"]
                if not valid(dest, info["sha256"]):
                    http_download(info["url"], dest, info["sha256"])
                save_cached_latest(latest_cache_dir, target, info, dest)
                archive = dest
                resolved_version = info["version"]
                resolved_commit = info["commit"]
            elif cached_latest is not None:
                archive, resolved_version, resolved_commit = cached_latest
            elif valid(cached_pinned, None):
                archive = cached_pinned
            else:
                build_from_fork(pinned_cache_dir, target_root, system, cached_pinned, names)
                archive = cached_pinned

    if archive is None or not valid(archive, digest):
        raise ValueError(f"Expected fork {asset} at {archive}")

    entries = []
    with (zipfile.ZipFile(archive) if windows else tarfile.open(archive, "r:gz")) as bundle:
        for name in names:
            data = bundle.read(name) if windows else bundle.extractfile(name).read()
            packed = name + ".gz"
            (out / packed).write_bytes(gzip.compress(data, compresslevel=6, mtime=0))
            sha = hashlib.sha256(data).hexdigest()
            entries.append(f'("{name}", "{sha}", include_bytes!("{packed}"))')
    (out / "cua_payload.rs").write_text(
        f'const VERSION: &str = "{resolved_version}";\n'
        + f'const FORK_COMMIT: &str = "{resolved_commit}";\n'
        + 'const PAYLOAD: &[(&str, &str, &[u8])] = &[\n'
        + ',\n'.join(entries)
        + '\n];\n',
        encoding="utf-8",
    )


if __name__ == "__main__":
    prepare(Path(sys.argv[1]), sys.argv[2], sys.argv[3])
