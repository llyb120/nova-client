"""Build a single-executable Nova with a pinned, offline Cua Driver payload."""
import gzip
import hashlib
import os
from pathlib import Path
import shutil
import sys
import tarfile
import tempfile
import urllib.request
import zipfile

VERSION = "0.73.7"
# GitHub release asset digests. The download and the checksum never share a trust source.
DIGESTS = {
    "darwin-universal": "5a20e20d1decb87a411edbc9bacc5da3496761abd09033a50fba56fe5876c9b9",
    "linux-arm64": "78fb9aa5808d9957a5d2fa1f6d65bd490ca1a724806760a71d38c51afd26d680",
    "linux-x86_64": "dd1fe766084961b7b13117b87321d7fc501ace870eb2d50330ef94921ba1081e",
    "windows-arm64": "61699be20963de8b535d60717da7c5205e416656da2d4e112dd13ccf46590190",
    "windows-x86_64": "6c631eabe1504c613d16567a2df245c441a7f37f11ca7818416e5085f9b2d8c3",
}


def valid(path, expected):
    return path.is_file() and hashlib.sha256(path.read_bytes()).hexdigest() == expected


def prepare(out, system, arch):
    target = "darwin-universal" if system == "macos" else f"{system}-{'arm64' if arch == 'aarch64' else arch}"
    digest = DIGESTS[target]
    windows = system == "windows"
    suffix = "zip" if windows else "tar.gz"
    asset = f"cua-driver-rs-{VERSION}-{target}-binary.{suffix}"
    out.mkdir(parents=True, exist_ok=True)
    source = os.environ.get("NOVA_CUA_ARCHIVE")
    archive = Path(source) if source else out / asset
    if not source and not valid(archive, digest):
        url = f"https://github.com/trycua/cua/releases/download/cua-driver-rs-v{VERSION}/{asset}"
        with tempfile.TemporaryDirectory(dir=out) as tmp:
            path = Path(tmp) / asset
            with urllib.request.urlopen(url, timeout=120) as response, path.open("wb") as dest:
                shutil.copyfileobj(response, dest)
            if not valid(path, digest):
                raise ValueError(f"Invalid SHA-256 for {asset}")
            path.replace(archive)
    if not valid(archive, digest):
        raise ValueError(f"Expected official {asset} with SHA-256 {digest}")
    names = ["cua-driver.exe", "cua-driver-uia.exe"] if windows else ["cua-driver"]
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
        + 'const PAYLOAD: &[(&str, &str, &[u8])] = &[\n'
        + ',\n'.join(entries) + '\n];\n', encoding="utf-8")


if __name__ == "__main__":
    prepare(Path(sys.argv[1]), sys.argv[2], sys.argv[3])
