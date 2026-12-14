"""Build a single-executable Nova with a pinned, offline Cua Driver payload from our fork."""
import gzip
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
import zipfile

FORK_REPO = "https://github.com/llyb120/cua"
VERSION = "0.75.4"
FORK_COMMIT = "b9029bd83eb21dabc370d11da78316cdc04104a5"
# When prebuilt release assets are published from FORK_REPO via nova-cua-driver-release.yml,
# set RELEASE_TAG (e.g. "nova-cua-v0.75.4-b9029bd8") and populate DIGESTS below so Nova builds
# download the verified archive directly without compiling cua-driver locally.
RELEASE_TAG: str | None = None
SPARSE_PATHS = ["libs/cua-driver", "libs/cua/crates", "libs/cua/skills", "libs/images"]

# Optional pinned release archive SHA-256 digests published from FORK_REPO.
# When a target has no published release digest yet, prepare_cua.py builds the
# pinned FORK_COMMIT once via sparse checkout and caches the archive in target/.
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
        # Ensure pinned FORK_COMMIT is checked out.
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
    cache_dir = target_root / "cua-fork-cache" / FORK_COMMIT
    cache_dir.mkdir(parents=True, exist_ok=True)

    source = os.environ.get("NOVA_CUA_ARCHIVE")
    archive = Path(source) if source else cache_dir / asset

    if source:
        if not valid(archive, digest):
            raise ValueError(f"Invalid NOVA_CUA_ARCHIVE for {asset}: {archive}")
    elif not valid(archive, digest):
        if digest:
            tag = RELEASE_TAG or f"nova-cua-v{VERSION}-{FORK_COMMIT[:8]}"
            url = f"{FORK_REPO}/releases/download/{tag}/{asset}"
            with tempfile.TemporaryDirectory(dir=cache_dir) as tmp:
                path = Path(tmp) / asset
                with urllib.request.urlopen(url, timeout=120) as response, path.open("wb") as dest:
                    shutil.copyfileobj(response, dest)
                if not valid(path, digest):
                    raise ValueError(f"Invalid SHA-256 for {asset}")
                path.replace(archive)
        else:
            build_from_fork(cache_dir, target_root, system, archive, names)

    if not valid(archive, digest):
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
        f'const VERSION: &str = "{VERSION}";\n'
        + f'const FORK_COMMIT: &str = "{FORK_COMMIT}";\n'
        + 'const PAYLOAD: &[(&str, &str, &[u8])] = &[\n'
        + ',\n'.join(entries)
        + '\n];\n',
        encoding="utf-8",
    )


if __name__ == "__main__":
    prepare(Path(sys.argv[1]), sys.argv[2], sys.argv[3])
