"""Offline unit tests for scripts/generate_deltas.py.

Run with:
    python -m unittest discover -s scripts -p "test_generate_deltas.py" -v
"""
from __future__ import annotations

import hashlib
import io
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import textwrap
import unittest
import urllib.error
import urllib.request
from unittest.mock import patch
import zipfile

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import generate_deltas as gd  # noqa: E402


def make_zip(path: Path, files: dict[str, bytes], *, symlinks: set[str] | None = None) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    symlinks = symlinks or set()
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as zf:
        for name, data in files.items():
            info = zipfile.ZipInfo(name)
            if name in symlinks:
                info.external_attr = (stat.S_IFLNK | 0o777) << 16
            zf.writestr(info, data)
    return path


def create_fake_delta_bin(
    directory: Path,
    *,
    patch_bytes: bytes | None = None,
    patch_size_by_old_sha: dict[str, int] | None = None,
    fail_for_old_sha: set[str] | None = None,
    corrupt_json: bool = False,
    wrong_algorithm: str | None = None,
) -> Path:
    """Create a cross-platform executable stub behaving like `nova-delta diff --json`."""
    directory.mkdir(parents=True, exist_ok=True)
    config = {
        "patch_bytes_hex": patch_bytes.hex() if patch_bytes is not None else None,
        "patch_size_by_old_sha": patch_size_by_old_sha or {},
        "fail_for_old_sha": sorted(fail_for_old_sha or set()),
        "corrupt_json": corrupt_json,
        "wrong_algorithm": wrong_algorithm,
    }
    config_path = directory / "stub_config.json"
    config_path.write_text(json.dumps(config), encoding="utf-8")

    stub_py = directory / "fake_nova_delta.py"
    stub_py.write_text(
        textwrap.dedent(
            f"""\
            import hashlib
            import json
            from pathlib import Path
            import sys

            cfg = json.loads(Path({str(config_path)!r}).read_text(encoding="utf-8"))
            args = sys.argv[1:]
            if not args or args[0] != "diff":
                sys.stderr.write("unsupported command\\n")
                raise SystemExit(2)

            def opt(flag):
                idx = args.index(flag)
                return Path(args[idx + 1])

            old_p = opt("--old")
            new_p = opt("--new")
            out_p = opt("--out")
            old_data = old_p.read_bytes()
            new_data = new_p.read_bytes()
            old_sha = hashlib.sha256(old_data).hexdigest()
            new_sha = hashlib.sha256(new_data).hexdigest()

            if old_sha in cfg["fail_for_old_sha"]:
                sys.stderr.write("simulated diff failure\\n")
                raise SystemExit(1)

            if cfg["corrupt_json"]:
                out_p.write_bytes(b"BSDIFF40dummy")
                sys.stdout.write("not-json\\n")
                raise SystemExit(0)

            if old_sha in cfg["patch_size_by_old_sha"]:
                payload = b"BSDIFF40" + (b"P" * max(0, cfg["patch_size_by_old_sha"][old_sha] - 8))
            elif cfg["patch_bytes_hex"] is not None:
                payload = bytes.fromhex(cfg["patch_bytes_hex"])
            else:
                payload = b"BSDIFF40" + old_sha[:16].encode("ascii") + b"->" + new_sha[:16].encode("ascii")

            out_p.parent.mkdir(parents=True, exist_ok=True)
            out_p.write_bytes(payload)
            patch_sha = hashlib.sha256(payload).hexdigest()

            result = {{
                "fromSha256": old_sha,
                "fromSize": len(old_data),
                "toSha256": new_sha,
                "toSize": len(new_data),
                "patchSha256": patch_sha,
                "patchSize": len(payload),
                "algorithm": cfg["wrong_algorithm"] or "bsdiff40",
            }}
            sys.stdout.write(json.dumps(result) + "\\n")
            """
        ),
        encoding="utf-8",
    )

    if os.name == "nt":
        wrapper = directory / "nova-delta.cmd"
        wrapper.write_text(
            f'@echo off\r\n"{sys.executable}" "{stub_py}" %*\r\n',
            encoding="utf-8",
        )
        return wrapper

    wrapper = directory / "nova-delta"
    wrapper.write_text(
        f'#!/bin/sh\nexec "{sys.executable}" "{stub_py}" "$@"\n',
        encoding="utf-8",
    )
    wrapper.chmod(wrapper.stat().st_mode | 0o755)
    return wrapper


class FakeHTTPResponse:
    def __init__(self, body: bytes, headers: dict[str, str] | None = None):
        self._buf = io.BytesIO(body)
        self.headers = headers or {}

    def read(self, amt: int = -1) -> bytes:
        return self._buf.read(amt)

    def __enter__(self) -> "FakeHTTPResponse":
        return self

    def __exit__(self, exc_type, exc, tb) -> bool:
        self._buf.close()
        return False


class FakeOpener:
    def __init__(self, routes: dict[str, FakeHTTPResponse | Exception | callable]):
        self.routes = routes
        self.requests: list[urllib.request.Request] = []

    def open(self, req: urllib.request.Request, timeout: int = 60):
        self.requests.append(req)
        url = req.full_url
        if url not in self.routes:
            raise urllib.error.HTTPError(url, 404, "Not Found", {}, None)
        handler = self.routes[url]
        if isinstance(handler, Exception):
            raise handler
        if callable(handler):
            return handler(req)
        return handler


class GenerateDeltasTests(unittest.TestCase):
    def test_platform_naming_and_zip_parsing(self):
        expected = {
            "windows-x86_64": ("nova", "Nova.exe", "nova-1.2.5.zip", "nova-delta-1.2.4-to-1.2.5.patch"),
            "macos-aarch64": (
                "nova-macos-aarch64",
                "Nova",
                "nova-macos-aarch64-1.2.5.zip",
                "nova-macos-aarch64-delta-1.2.4-to-1.2.5.patch",
            ),
            "macos-x86_64": (
                "nova-macos-x86_64",
                "Nova",
                "nova-macos-x86_64-1.2.5.zip",
                "nova-macos-x86_64-delta-1.2.4-to-1.2.5.patch",
            ),
            "linux-x86_64": (
                "nova-linux-x86_64",
                "Nova",
                "nova-linux-x86_64-1.2.5.zip",
                "nova-linux-x86_64-delta-1.2.4-to-1.2.5.patch",
            ),
            "linux-aarch64": (
                "nova-linux-aarch64",
                "Nova",
                "nova-linux-aarch64-1.2.5.zip",
                "nova-linux-aarch64-delta-1.2.4-to-1.2.5.patch",
            ),
        }
        for key, (prefix, exe, zip_name, patch_name) in expected.items():
            spec = gd.PLATFORM_BY_KEY[key]
            self.assertEqual(spec.asset_prefix, prefix)
            self.assertEqual(spec.exe_name, exe)
            self.assertEqual(gd.zip_asset_name(spec, "1.2.5"), zip_name)
            self.assertEqual(gd.patch_asset_name(spec, "1.2.4", "1.2.5"), patch_name)
            parsed = gd.parse_platform_zip_filename(zip_name)
            self.assertIsNotNone(parsed)
            self.assertEqual(parsed[0].key, key)
            self.assertEqual(parsed[1], "1.2.5")

        # Must NEVER match Windows full runtime bundle or unknown prefixes
        for ignored in (
            "nova-full-1.2.5.zip",
            "nova-unknown-1.2.5.zip",
            "nova-macos-1.2.5.zip",
            "other-1.2.5.zip",
            "nova-delta-1.2.4-to-1.2.5.zip",
        ):
            self.assertIsNone(gd.parse_platform_zip_filename(ignored), ignored)

        # Semver sorting: 1.2.10 > 1.2.9 and final > prerelease
        self.assertGreater(gd.parse_version_key("1.2.10"), gd.parse_version_key("1.2.9"))
        self.assertGreater(gd.parse_version_key("1.2.3"), gd.parse_version_key("1.2.3-rc.1"))
        self.assertEqual(gd.normalize_version("v1.2.3"), "1.2.3")
        self.assertEqual(gd.normalize_version("dev-v1.2.3"), "1.2.3")
        self.assertEqual(gd.normalize_version("1.2.3"), "1.2.3")

    def test_safe_zip_exe_extraction(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            # 1. Root executable
            z_root = make_zip(root / "root.zip", {"Nova.exe": b"WIN-ROOT-BIN"})
            sha, size = gd.extract_exe_from_zip(z_root, "Nova.exe", root / "out1.exe")
            self.assertEqual(sha, hashlib.sha256(b"WIN-ROOT-BIN").hexdigest())
            self.assertEqual(size, len(b"WIN-ROOT-BIN"))
            self.assertEqual((root / "out1.exe").read_bytes(), b"WIN-ROOT-BIN")

            # 2. Single-nested executable + ignores __MACOSX AppleDouble
            z_nested = make_zip(
                root / "nested.zip",
                {
                    "__MACOSX/._Nova": b"junk",
                    "nova-1.2.3/Nova": b"MAC-NESTED-BIN",
                },
            )
            sha, size = gd.extract_exe_from_zip(z_nested, "Nova", root / "out2")
            self.assertEqual(sha, hashlib.sha256(b"MAC-NESTED-BIN").hexdigest())
            self.assertEqual(size, len(b"MAC-NESTED-BIN"))

            # 3. Root preferred over nested; exact name preferred over fallback .exe
            z_prio = make_zip(
                root / "prio.zip",
                {
                    "other.exe": b"OTHER",
                    "sub/Nova.exe": b"NESTED-NOVA",
                },
            )
            sha, _ = gd.extract_exe_from_zip(z_prio, "Nova.exe", root / "out3.exe")
            self.assertEqual(sha, hashlib.sha256(b"NESTED-NOVA").hexdigest())

            z_root_over_nested = make_zip(
                root / "root_over_nested.zip",
                {
                    "sub/Nova.exe": b"NESTED-NOVA",
                    "Nova.exe": b"ROOT-NOVA",
                },
            )
            sha, _ = gd.extract_exe_from_zip(z_root_over_nested, "Nova.exe", root / "out4.exe")
            self.assertEqual(sha, hashlib.sha256(b"ROOT-NOVA").hexdigest())

            # 4. Windows fallback .exe at root/single-nested
            z_fallback = make_zip(root / "fb.zip", {"pkg/Custom.exe": b"FB-EXE"})
            sha, _ = gd.extract_exe_from_zip(z_fallback, "Nova.exe", root / "out5.exe")
            self.assertEqual(sha, hashlib.sha256(b"FB-EXE").hexdigest())

            # 5. Unsafe entries & invalid archives rejected
            for bad_name in ("../Nova.exe", "dir/../Nova.exe", "/Nova.exe", "C:Nova.exe"):
                z_bad = make_zip(root / f"bad_{abs(hash(bad_name))}.zip", {bad_name: b"evil"})
                with self.assertRaisesRegex(ValueError, "Unsafe path"):
                    gd.extract_exe_from_zip(z_bad, "Nova.exe", root / "bad_out.exe")

            z_sym = make_zip(root / "sym.zip", {"Nova": b"/etc/passwd"}, symlinks={"Nova"})
            with self.assertRaisesRegex(ValueError, "Unsafe symlink"):
                gd.extract_exe_from_zip(z_sym, "Nova", root / "sym_out")

            z_empty = make_zip(root / "empty.zip", {"Nova": b""})
            with self.assertRaisesRegex(ValueError, "empty"):
                gd.extract_exe_from_zip(z_empty, "Nova", root / "empty_out")

            z_missing = make_zip(root / "missing.zip", {"README.txt": b"hi"})
            with self.assertRaisesRegex(ValueError, "not found"):
                gd.extract_exe_from_zip(z_missing, "Nova", root / "missing_out")

    def test_discover_current_assets_nested_and_ignores_full_zip(self):
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp) / "dist"
            make_zip(dist / "update-zip-windows" / "nova-1.2.5.zip", {"Nova.exe": b"win"})
            make_zip(dist / "update-zip-windows" / "nova-full-1.2.5.zip", {"Nova.exe": b"full"})
            make_zip(
                dist / "update-zip-macos-aarch64" / "nova-macos-aarch64-1.2.5.zip",
                {"Nova": b"mac-arm"},
            )
            make_zip(
                dist / "update-zip-linux" / "nova-linux-x86_64-1.2.5.zip",
                {"Nova": b"linux"},
            )
            make_zip(dist / "old" / "nova-1.2.4.zip", {"Nova.exe": b"old-win"})

            found = gd.discover_current_assets(dist, "1.2.5")
            self.assertEqual(
                list(found.keys()),
                ["windows-x86_64", "macos-aarch64", "linux-x86_64"],
            )
            self.assertEqual(found["windows-x86_64"].name, "nova-1.2.5.zip")

            with self.assertRaises(FileNotFoundError):
                gd.discover_current_assets(Path(tmp) / "nonexistent", "1.2.5")

    def test_prev_dir_history_window_schema_and_excludes_current(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            assets_dir = root / "dist"
            prev_dir = root / "prev"
            out_dir = root / "out"
            delta_bin = create_fake_delta_bin(root / "bin")

            # Use incompressible-ish large blobs so zip size >> small stub patch size
            win_new = bytes((i * 31 + 7) % 256 for i in range(4096))
            mac_new = bytes((i * 17 + 3) % 256 for i in range(4096))
            win_new_zip = make_zip(
                assets_dir / "update-zip-windows" / "nova-1.2.11.zip", {"Nova.exe": win_new}
            )
            make_zip(assets_dir / "update-zip-windows" / "nova-full-1.2.11.zip", {"Nova.exe": win_new})
            mac_new_zip = make_zip(
                assets_dir / "update-zip-macos-aarch64" / "nova-macos-aarch64-1.2.11.zip",
                {"Nova": mac_new},
            )

            # Create 7 prior releases + same target version + nova-full zip
            # Expected top K=5: 1.2.10, 1.2.9, 1.2.8, 1.2.7, 1.2.6 (1.2.5 and 1.2.4 dropped, 1.2.11 excluded)
            for minor_patch in (4, 5, 6, 7, 8, 9, 10, 11):
                ver = f"1.2.{minor_patch}"
                make_zip(
                    prev_dir / f"v{ver}" / f"nova-{ver}.zip",
                    {"Nova.exe": f"WIN-OLD-{ver}-".encode() + win_new[32:]},
                )
                make_zip(
                    prev_dir / f"v{ver}" / f"nova-full-{ver}.zip",
                    {"Nova.exe": b"SHOULD-BE-IGNORED"},
                )
                if minor_patch >= 8:
                    make_zip(
                        prev_dir / f"nova-macos-aarch64-{ver}.zip",
                        {"Nova": f"MAC-OLD-{ver}-".encode() + mac_new[32:]},
                    )

            manifest = gd.generate_deltas(
                version="1.2.11",
                channel="release",
                assets_dir=assets_dir,
                out_dir=out_dir,
                delta_bin=delta_bin,
                max_prev=5,
                max_ratio=0.85,
                prev_dir=prev_dir,
                jobs=2,
            )

            # Verify manifest written cleanly to disk
            manifest_file = out_dir / "update-manifest.json"
            self.assertTrue(manifest_file.is_file())
            on_disk = json.loads(manifest_file.read_text(encoding="utf-8"))
            self.assertEqual(on_disk, manifest)

            # Exact top-level schema keys
            self.assertEqual(
                set(manifest.keys()),
                {"schemaVersion", "version", "channel", "algorithm", "platforms"},
            )
            self.assertEqual(manifest["schemaVersion"], 1)
            self.assertEqual(manifest["version"], "1.2.11")
            self.assertEqual(manifest["channel"], "release")
            self.assertEqual(manifest["algorithm"], "bsdiff40")
            self.assertEqual(list(manifest["platforms"].keys()), ["windows-x86_64", "macos-aarch64"])

            # Verify Windows entry
            win_entry = manifest["platforms"]["windows-x86_64"]
            self.assertEqual(win_entry["assetPrefix"], "nova")
            self.assertEqual(win_entry["exeName"], "Nova.exe")
            self.assertEqual(
                win_entry["full"],
                {
                    "asset": "nova-1.2.11.zip",
                    "size": win_new_zip.stat().st_size,
                    "sha256": hashlib.sha256(win_new_zip.read_bytes()).hexdigest(),
                    "exeSize": len(win_new),
                    "exeSha256": hashlib.sha256(win_new).hexdigest(),
                },
            )
            win_from_versions = [d["fromVersion"] for d in win_entry["deltas"]]
            self.assertEqual(win_from_versions, ["1.2.10", "1.2.9", "1.2.8", "1.2.7", "1.2.6"])
            for delta in win_entry["deltas"]:
                self.assertEqual(
                    set(delta.keys()),
                    {"fromVersion", "fromSha256", "toSha256", "toSize", "asset", "size", "sha256"},
                )
                patch_path = out_dir / delta["asset"]
                self.assertTrue(patch_path.is_file())
                self.assertEqual(delta["size"], patch_path.stat().st_size)
                self.assertEqual(delta["sha256"], hashlib.sha256(patch_path.read_bytes()).hexdigest())
                self.assertEqual(delta["toSha256"], hashlib.sha256(win_new).hexdigest())
                self.assertEqual(delta["toSize"], len(win_new))

            # Verify macOS entry (only versions 1.2.10, 1.2.9, 1.2.8 existed)
            mac_entry = manifest["platforms"]["macos-aarch64"]
            self.assertEqual([d["fromVersion"] for d in mac_entry["deltas"]], ["1.2.10", "1.2.9", "1.2.8"])
            self.assertEqual(mac_entry["full"]["asset"], mac_new_zip.name)

            # No temporary files left in out_dir
            emitted = {p.name for p in out_dir.iterdir()}
            expected_files = {"update-manifest.json"}
            for p_entry in manifest["platforms"].values():
                for delta in p_entry["deltas"]:
                    expected_files.add(delta["asset"])
            self.assertEqual(emitted, expected_files)

    def test_max_ratio_skips_oversized_patches_and_removes_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            assets_dir = root / "dist"
            prev_dir = root / "prev"
            out_dir = root / "out"

            new_exe = bytes((i * 73 + 11) % 256 for i in range(2000))
            new_zip = make_zip(assets_dir / "nova-linux-x86_64-2.0.0.zip", {"Nova": new_exe})
            zip_size = new_zip.stat().st_size

            old_small = b"OLD-SMALL-" + new_exe[20:]
            old_exact = b"OLD-EXACT-" + new_exe[20:]
            old_huge = b"OLD-HUGE--" + new_exe[20:]
            make_zip(prev_dir / "nova-linux-x86_64-1.9.9.zip", {"Nova": old_small})
            make_zip(prev_dir / "nova-linux-x86_64-1.9.8.zip", {"Nova": old_exact})
            make_zip(prev_dir / "nova-linux-x86_64-1.9.7.zip", {"Nova": old_huge})

            # 0.50 ratio threshold: small (< 50%) kept, exact (== 50% rounded up) & huge skipped
            limit = int(zip_size * 0.50)
            delta_bin = create_fake_delta_bin(
                root / "bin",
                patch_size_by_old_sha={
                    hashlib.sha256(old_small).hexdigest(): max(16, limit - 50),
                    hashlib.sha256(old_exact).hexdigest(): limit + (0 if limit >= zip_size * 0.50 else 1),
                    hashlib.sha256(old_huge).hexdigest(): zip_size + 100,
                },
            )

            manifest = gd.generate_deltas(
                version="2.0.0",
                channel="release",
                assets_dir=assets_dir,
                out_dir=out_dir,
                delta_bin=delta_bin,
                max_ratio=0.50,
                prev_dir=prev_dir,
            )

            deltas = manifest["platforms"]["linux-x86_64"]["deltas"]
            self.assertEqual([d["fromVersion"] for d in deltas], ["1.9.9"])
            self.assertEqual(
                {p.name for p in out_dir.iterdir()},
                {"update-manifest.json", "nova-linux-x86_64-delta-1.9.9-to-2.0.0.patch"},
            )

    def test_deduplicates_deltas_by_from_sha256_keeping_newest(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            assets_dir = root / "dist"
            prev_dir = root / "prev"
            out_dir = root / "out"
            delta_bin = create_fake_delta_bin(root / "bin")

            new_exe = bytes((i * 29 + 5) % 256 for i in range(2048))
            dup_old_exe = bytes((i * 41 + 9) % 256 for i in range(2048))
            unique_old_exe = bytes((i * 53 + 13) % 256 for i in range(2048))

            make_zip(assets_dir / "nova-1.0.5.zip", {"Nova.exe": new_exe})
            # 1.0.4 and 1.0.2 have identical Nova.exe bytes -> keep 1.0.4, skip 1.0.2
            make_zip(prev_dir / "nova-1.0.4.zip", {"Nova.exe": dup_old_exe})
            make_zip(prev_dir / "nova-1.0.3.zip", {"Nova.exe": unique_old_exe})
            make_zip(prev_dir / "nova-1.0.2.zip", {"Nova.exe": dup_old_exe})

            manifest = gd.generate_deltas(
                version="1.0.5",
                channel="release",
                assets_dir=assets_dir,
                out_dir=out_dir,
                delta_bin=delta_bin,
                prev_dir=prev_dir,
            )

            deltas = manifest["platforms"]["windows-x86_64"]["deltas"]
            self.assertEqual([d["fromVersion"] for d in deltas], ["1.0.4", "1.0.3"])
            self.assertFalse((out_dir / "nova-delta-1.0.2-to-1.0.5.patch").exists())

    def test_first_release_and_error_resilience(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            assets_dir = root / "dist"
            new_exe = bytes((i * 19 + 1) % 256 for i in range(2048))
            make_zip(assets_dir / "nova-1.0.0.zip", {"Nova.exe": new_exe})

            # Case 1: No prior source at all (first release)
            out1 = root / "out1"
            manifest1 = gd.generate_deltas(
                version="1.0.0",
                channel="release",
                assets_dir=assets_dir,
                out_dir=out1,
                delta_bin=root / "does-not-exist",
            )
            self.assertEqual(manifest1["platforms"]["windows-x86_64"]["deltas"], [])
            self.assertEqual(manifest1["platforms"]["windows-x86_64"]["full"]["exeSize"], len(new_exe))
            self.assertTrue((out1 / "update-manifest.json").is_file())

            # Case 2: One corrupt old zip + one diff failure + one valid old zip
            prev_dir = root / "prev"
            prev_dir.mkdir()
            (prev_dir / "nova-0.9.9.zip").write_bytes(b"not a zip at all")
            fail_exe = b"FAIL-DIFF-" + new_exe[20:]
            ok_exe = b"OK-DIFF---" + new_exe[20:]
            make_zip(prev_dir / "nova-0.9.8.zip", {"Nova.exe": fail_exe})
            make_zip(prev_dir / "nova-0.9.7.zip", {"Nova.exe": ok_exe})

            delta_bin = create_fake_delta_bin(
                root / "bin",
                fail_for_old_sha={hashlib.sha256(fail_exe).hexdigest()},
            )
            out2 = root / "out2"
            manifest2 = gd.generate_deltas(
                version="1.0.0",
                channel="release",
                assets_dir=assets_dir,
                out_dir=out2,
                delta_bin=delta_bin,
                prev_dir=prev_dir,
            )
            self.assertEqual(
                [d["fromVersion"] for d in manifest2["platforms"]["windows-x86_64"]["deltas"]],
                ["0.9.7"],
            )

            # Case 3: Corrupt JSON or wrong algorithm from nova-delta -> warn & skip, still emit full
            bad_json_bin = create_fake_delta_bin(root / "bin_bad_json", corrupt_json=True)
            out3 = root / "out3"
            manifest3 = gd.generate_deltas(
                version="1.0.0",
                channel="release",
                assets_dir=assets_dir,
                out_dir=out3,
                delta_bin=bad_json_bin,
                prev_dir=prev_dir,
            )
            self.assertEqual(manifest3["platforms"]["windows-x86_64"]["deltas"], [])
            self.assertEqual({p.name for p in out3.iterdir()}, {"update-manifest.json"})

            # Case 4: Missing nova-delta binary with prior zips -> warn & emit full-only manifest
            out4 = root / "out4"
            manifest4 = gd.generate_deltas(
                version="1.0.0",
                channel="release",
                assets_dir=assets_dir,
                out_dir=out4,
                delta_bin=root / "missing-nova-delta",
                prev_dir=prev_dir,
            )
            self.assertEqual(manifest4["platforms"]["windows-x86_64"]["deltas"], [])

    def test_github_channel_filtering_pagination_and_resilience(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            assets_dir = root / "dist"
            out_rel = root / "out_rel"
            out_dev = root / "out_dev"
            delta_bin = create_fake_delta_bin(root / "bin")

            new_exe = bytes((i * 37 + 2) % 256 for i in range(3000))
            make_zip(assets_dir / "nova-1.2.5.zip", {"Nova.exe": new_exe})

            def zip_bytes(tag: str) -> bytes:
                p = root / f"tmp_{tag}.zip"
                make_zip(p, {"Nova.exe": f"OLD-{tag}-".encode() + new_exe[20:]})
                return p.read_bytes()

            z_v124 = zip_bytes("v124")
            z_v123 = zip_bytes("v123")
            z_dev124 = zip_bytes("dev124")
            z_dev123 = zip_bytes("dev123")

            page1 = [
                # Current target release -> must be excluded
                {
                    "tag_name": "v1.2.5",
                    "draft": False,
                    "prerelease": False,
                    "published_at": "2026-12-05T10:00:00Z",
                    "assets": [
                        {
                            "name": "nova-1.2.5.zip",
                            "url": "https://api.example/assets/v125",
                            "browser_download_url": "https://cdn.example/v125.zip",
                        }
                    ],
                },
                # Draft release -> must be excluded
                {
                    "tag_name": "v1.2.4",
                    "draft": True,
                    "prerelease": False,
                    "published_at": "2026-12-04T12:00:00Z",
                    "assets": [],
                },
                # Valid release v1.2.4 (API url fails, falls back to browser_download_url!)
                {
                    "tag_name": "v1.2.4",
                    "draft": False,
                    "prerelease": False,
                    "published_at": "2026-12-04T10:00:00Z",
                    "assets": [
                        {
                            "name": "nova-1.2.4.zip",
                            "url": "https://api.example/assets/v124-broken",
                            "browser_download_url": "https://cdn.example/v124.zip",
                        }
                    ],
                },
                # Develop prerelease dev-v1.2.4 (ignored on release channel, picked on develop channel)
                {
                    "tag_name": "dev-v1.2.4",
                    "draft": False,
                    "prerelease": True,
                    "published_at": "2026-12-04T09:00:00Z",
                    "assets": [
                        {
                            "name": "nova-1.2.4.zip",
                            "url": "https://api.example/assets/dev124",
                            "browser_download_url": "https://cdn.example/dev124.zip",
                        }
                    ],
                },
                # Develop non-prerelease -> ignored on develop channel (matches updater.rs)
                {
                    "tag_name": "dev-v1.2.9",
                    "draft": False,
                    "prerelease": False,
                    "published_at": "2026-12-04T08:00:00Z",
                    "assets": [],
                },
                # Broken download release v1.2.2 -> should warn and continue
                {
                    "tag_name": "v1.2.2",
                    "draft": False,
                    "prerelease": False,
                    "published_at": "2026-12-02T10:00:00Z",
                    "assets": [
                        {
                            "name": "nova-1.2.2.zip",
                            "url": "https://api.example/assets/v122-fail",
                            "browser_download_url": "https://cdn.example/v122-fail.zip",
                        }
                    ],
                },
            ]
            page2 = [
                {
                    "tag_name": "v1.2.3",
                    "draft": False,
                    "prerelease": False,
                    "published_at": "2026-12-03T10:00:00Z",
                    "assets": [
                        {
                            "name": "nova-1.2.3.zip",
                            "url": "https://api.example/assets/v123",
                            "browser_download_url": "https://cdn.example/v123.zip",
                        }
                    ],
                },
                {
                    "tag_name": "dev-v1.2.3",
                    "draft": False,
                    "prerelease": True,
                    "published_at": "2026-12-03T09:00:00Z",
                    "assets": [
                        {
                            "name": "nova-1.2.3.zip",
                            "url": "https://api.example/assets/dev123",
                            "browser_download_url": "https://cdn.example/dev123.zip",
                        }
                    ],
                },
            ]

            def make_opener():
                return FakeOpener(
                    {
                        "https://api.example/repos/owner/nova/releases?per_page=100": lambda _r: FakeHTTPResponse(
                            json.dumps(page1).encode("utf-8"),
                            headers={
                                "Link": '<https://api.example/repos/owner/nova/releases?per_page=100&page=2>; rel="next"'
                            },
                        ),
                        "https://api.example/repos/owner/nova/releases?per_page=100&page=2": lambda _r: FakeHTTPResponse(
                            json.dumps(page2).encode("utf-8")
                        ),
                        "https://api.example/assets/v124-broken": OSError("temporary api failure"),
                        "https://cdn.example/v124.zip": lambda _r: FakeHTTPResponse(z_v124),
                        "https://api.example/assets/v123": lambda _r: FakeHTTPResponse(z_v123),
                        "https://api.example/assets/dev124": lambda _r: FakeHTTPResponse(z_dev124),
                        "https://api.example/assets/dev123": lambda _r: FakeHTTPResponse(z_dev123),
                        "https://api.example/assets/v122-fail": OSError("network timeout"),
                        "https://cdn.example/v122-fail.zip": OSError("cdn timeout"),
                    }
                )

            with patch.dict(os.environ, {"GH_TOKEN": "test-secret-token"}, clear=False):
                opener_rel = make_opener()
                manifest_rel = gd.generate_deltas(
                    version="1.2.5",
                    channel="release",
                    assets_dir=assets_dir,
                    out_dir=out_rel,
                    delta_bin=delta_bin,
                    max_prev=5,
                    github_repo="owner/nova",
                    api_base="https://api.example",
                    opener=opener_rel,
                )
                self.assertEqual(manifest_rel["channel"], "release")
                self.assertEqual(
                    [d["fromVersion"] for d in manifest_rel["platforms"]["windows-x86_64"]["deltas"]],
                    ["1.2.4", "1.2.3"],
                )
                # Confirm Authorization header was sent on GitHub API listing
                list_req = opener_rel.requests[0]
                self.assertEqual(list_req.get_header("Authorization"), "Bearer test-secret-token")

                opener_dev = make_opener()
                manifest_dev = gd.generate_deltas(
                    version="1.2.5",
                    channel="develop",
                    assets_dir=assets_dir,
                    out_dir=out_dev,
                    delta_bin=delta_bin,
                    max_prev=5,
                    github_repo="owner/nova",
                    api_base="https://api.example",
                    opener=opener_dev,
                )
                self.assertEqual(manifest_dev["channel"], "develop")
                self.assertEqual(
                    [d["fromVersion"] for d in manifest_dev["platforms"]["windows-x86_64"]["deltas"]],
                    ["1.2.4", "1.2.3"],
                )

                # GitHub API failure must NOT fail release generation
                failing_opener = FakeOpener(
                    {
                        "https://api.example/repos/owner/nova/releases?per_page=100": OSError(
                            "api offline"
                        )
                    }
                )
                out_offline = root / "out_offline"
                manifest_offline = gd.generate_deltas(
                    version="1.2.5",
                    channel="release",
                    assets_dir=assets_dir,
                    out_dir=out_offline,
                    delta_bin=delta_bin,
                    github_repo="owner/nova",
                    api_base="https://api.example",
                    opener=failing_opener,
                )
                self.assertEqual(manifest_offline["platforms"]["windows-x86_64"]["deltas"], [])
                self.assertTrue((out_offline / "update-manifest.json").is_file())

    def test_cross_origin_redirect_strips_auth_headers(self):
        handler = gd._CrossOriginAuthStripRedirectHandler()
        orig = urllib.request.Request(
            "https://api.github.com/repos/owner/repo/releases/assets/123",
            headers={
                "Authorization": "Bearer secret",
                "Accept": "application/octet-stream",
                "X-GitHub-Api-Version": "2022-11-28",
                "User-Agent": "nova-delta-generator",
            },
        )
        # Cross-origin redirect to CDN must strip sensitive/GitHub-only headers
        cross_req = handler.redirect_request(
            orig,
            None,
            302,
            "Found",
            {},
            "https://objects.githubusercontent.com/signed-blob?token=abc",
        )
        self.assertIsNotNone(cross_req)
        self.assertIsNone(cross_req.get_header("Authorization"))
        self.assertIsNone(cross_req.get_header("Accept"))
        self.assertIsNone(cross_req.get_header("X-github-api-version"))
        self.assertEqual(cross_req.get_header("User-agent"), "nova-delta-generator")

        # Same-origin redirect keeps Authorization
        same_req = handler.redirect_request(
            orig,
            None,
            302,
            "Found",
            {},
            "https://api.github.com/repositories/999/releases/assets/123",
        )
        self.assertIsNotNone(same_req)
        self.assertEqual(same_req.get_header("Authorization"), "Bearer secret")

    def test_cli_main_entrypoint(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            assets_dir = root / "dist"
            prev_dir = root / "prev"
            out_dir = root / "out"
            delta_bin = create_fake_delta_bin(root / "bin")

            new_exe = bytes((i * 13 + 7) % 256 for i in range(2048))
            old_exe = b"PREV-" + new_exe[5:]
            make_zip(assets_dir / "nova-linux-aarch64-3.0.1.zip", {"Nova": new_exe})
            make_zip(prev_dir / "nova-linux-aarch64-3.0.0.zip", {"Nova": old_exe})

            exit_code = gd.main(
                [
                    "--version",
                    "3.0.1",
                    "--channel",
                    "develop",
                    "--assets-dir",
                    str(assets_dir),
                    "--out-dir",
                    str(out_dir),
                    "--delta-bin",
                    str(delta_bin),
                    "--prev-dir",
                    str(prev_dir),
                    "--max-prev",
                    "5",
                    "--max-ratio",
                    "0.85",
                    "--jobs",
                    "1",
                ]
            )
            self.assertEqual(exit_code, 0)
            manifest = json.loads((out_dir / "update-manifest.json").read_text(encoding="utf-8"))
            self.assertEqual(manifest["channel"], "develop")
            self.assertEqual(manifest["version"], "3.0.1")
            deltas = manifest["platforms"]["linux-aarch64"]["deltas"]
            self.assertEqual(len(deltas), 1)
            self.assertEqual(deltas[0]["asset"], "nova-linux-aarch64-delta-3.0.0-to-3.0.1.patch")

    def test_resolve_delta_bin_respects_cargo_target_dir(self):
        exe_suffix = ".exe" if os.name == "nt" else ""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            explicit_bin = root / f"custom{exe_suffix}"
            self.assertEqual(gd.resolve_delta_bin(str(explicit_bin)), explicit_bin)

            target_dir = root / "cargo-target"
            bin_path = target_dir / "release" / f"nova-delta{exe_suffix}"
            bin_path.parent.mkdir(parents=True, exist_ok=True)
            bin_path.write_bytes(b"stub")
            with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(target_dir)}, clear=False):
                self.assertEqual(gd.resolve_delta_bin(None), bin_path)

    def test_real_nova_delta_roundtrip_if_built(self):
        real_bin = gd.resolve_delta_bin(None)
        if real_bin is None or not real_bin.is_file():
            self.skipTest(f"Real nova-delta binary not built at {real_bin}")

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            assets_dir = root / "dist"
            prev_dir = root / "prev"
            out_dir = root / "out"

            # Synthetic realistic binary (64 KiB with localized edits & block shift)
            base = bytes(((i * 251 + 17) ^ (i >> 3)) & 0xFF for i in range(65536))
            old_exe = base
            new_exe = base[:10000] + b"NEW-SECTION-INSERTED-HERE!" + base[10000:40000] + b"\x90" * 64 + base[40064:]

            make_zip(assets_dir / "nova-1.5.1.zip", {"Nova.exe": new_exe})
            make_zip(prev_dir / "nova-1.5.0.zip", {"Nova.exe": old_exe})

            manifest = gd.generate_deltas(
                version="1.5.1",
                channel="release",
                assets_dir=assets_dir,
                out_dir=out_dir,
                delta_bin=real_bin,
                prev_dir=prev_dir,
            )
            deltas = manifest["platforms"]["windows-x86_64"]["deltas"]
            self.assertEqual(len(deltas), 1)
            delta = deltas[0]
            patch_path = out_dir / delta["asset"]
            self.assertTrue(patch_path.read_bytes().startswith(b"BSDIFF40"))

            old_path = root / "old.exe"
            rebuilt_path = root / "rebuilt.exe"
            old_path.write_bytes(old_exe)
            proc = subprocess.run(
                [
                    str(real_bin),
                    "apply",
                    "--old",
                    str(old_path),
                    "--patch",
                    str(patch_path),
                    "--out",
                    str(rebuilt_path),
                    "--patch-sha256",
                    delta["sha256"],
                    "--to-sha256",
                    delta["toSha256"],
                    "--to-size",
                    str(delta["toSize"]),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(rebuilt_path.read_bytes(), new_exe)

    def test_merge_manifest_preserves_existing_platforms_and_ignores_mismatch(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            win_dir = root / "win"
            mac_dir = root / "mac"
            linux_dir = root / "linux"
            out_win = root / "out_win"
            out_mac = root / "out_mac"
            out_linux = root / "out_linux"
            delta_bin = create_fake_delta_bin(root / "bin")

            make_zip(win_dir / "nova-2.1.0.zip", {"Nova.exe": b"WIN-2.1.0" * 100})
            make_zip(mac_dir / "nova-macos-aarch64-2.1.0.zip", {"Nova": b"MAC-2.1.0" * 100})
            make_zip(linux_dir / "nova-linux-x86_64-2.1.0.zip", {"Nova": b"LIN-2.1.0" * 100})

            # Step 1: Primary Windows release generates initial manifest
            m1 = gd.generate_deltas(
                version="2.1.0",
                channel="develop",
                assets_dir=win_dir,
                out_dir=out_win,
                delta_bin=delta_bin,
                max_prev=0,
            )
            self.assertEqual(set(m1["platforms"].keys()), {"windows-x86_64"})

            # Step 2: Async macOS attach merges into Windows manifest
            m2 = gd.generate_deltas(
                version="2.1.0",
                channel="develop",
                assets_dir=mac_dir,
                out_dir=out_mac,
                delta_bin=delta_bin,
                max_prev=0,
                merge_manifest=out_win / "update-manifest.json",
            )
            self.assertEqual(set(m2["platforms"].keys()), {"windows-x86_64", "macos-aarch64"})
            self.assertEqual(m2["platforms"]["windows-x86_64"], m1["platforms"]["windows-x86_64"])

            # Step 3: Async Linux attach merges into Windows+macOS manifest
            m3 = gd.generate_deltas(
                version="2.1.0",
                channel="develop",
                assets_dir=linux_dir,
                out_dir=out_linux,
                delta_bin=delta_bin,
                max_prev=0,
                merge_manifest=out_mac / "update-manifest.json",
            )
            self.assertEqual(
                set(m3["platforms"].keys()),
                {"windows-x86_64", "macos-aarch64", "linux-x86_64"},
            )

            # Mismatched version/channel merge manifest must be ignored safely
            empty_dir = root / "empty"
            empty_dir.mkdir()
            m4 = gd.generate_deltas(
                version="2.1.1",
                channel="develop",
                assets_dir=empty_dir,
                out_dir=root / "out_mismatch",
                delta_bin=delta_bin,
                max_prev=0,
                merge_manifest=out_linux / "update-manifest.json",
            )
            self.assertEqual(m4["platforms"], {})

    def test_platform_release_tags_are_prior_baselines(self):
        cases = [
            ("release", "linux-v1.2.4", "1.2.4", False),
            ("release", "macos-v1.2.4", "1.2.4", False),
            ("develop", "linux-dev-v1.2.4", "1.2.4", True),
            ("develop", "macos-dev-v1.2.4", "1.2.4", True),
            ("release", "v1.2.4", "1.2.4", False),
            ("develop", "dev-v1.2.4", "1.2.4", True),
        ]
        for channel, tag, version, prerelease in cases:
            rel = {"tag_name": tag, "draft": False, "prerelease": prerelease}
            self.assertEqual(gd.match_channel_release(rel, channel, "1.2.5"), version, tag)
            self.assertIsNone(gd.match_channel_release(rel, channel, "1.2.4"), tag)
            self.assertIsNone(gd.match_channel_release({**rel, "draft": True}, channel, "1.2.5"), tag)
        for tag in ("linux-v1.2.4", "macos-v1.2.4", "linux-dev-v1.2.4", "v1.2.4"):
            rel = {"tag_name": tag, "draft": False, "prerelease": tag.startswith("linux-dev")}
            expected_channel = "develop" if "dev-v" in tag else "release"
            other = "release" if expected_channel == "develop" else "develop"
            self.assertIsNone(gd.match_channel_release(rel, other, "9.9.9"), tag)

    def test_github_prior_merges_platform_releases_by_platform_key(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            new_exe = bytes((i * 11 + 3) % 256 for i in range(3000))
            assets_dir = root / "dist"
            make_zip(assets_dir / "nova-linux-x86_64-1.2.5.zip", {"Nova": new_exe})
            make_zip(assets_dir / "nova-macos-aarch64-1.2.5.zip", {"Nova": new_exe})
            delta_bin = create_fake_delta_bin(root / "bin")

            def zip_bytes(name: str, marker: str) -> bytes:
                p = root / name
                make_zip(p, {"Nova": marker.encode() * 30 + new_exe[60:]})
                return p.read_bytes()

            assets = {
                "https://api.example/linux-1.2.4": zip_bytes("a.zip", "LIN124"),
                "https://api.example/macos-1.2.4": zip_bytes("b.zip", "MAC124"),
                "https://api.example/linux-1.2.3": zip_bytes("c.zip", "LIN123"),
                "https://api.example/legacy-linux-1.2.2": zip_bytes("d.zip", "LIN122"),
                "https://api.example/legacy-mac-1.2.2": zip_bytes("e.zip", "MAC122"),
                "https://api.example/win-1.2.4": zip_bytes("f.zip", "WIN124"),
            }
            page1 = [
                {
                    "tag_name": "v1.2.4",
                    "draft": False,
                    "prerelease": False,
                    "published_at": "2026-12-10T08:00:00Z",
                    "assets": [
                        {"name": "nova-1.2.4.zip", "url": "https://api.example/win-1.2.4"},
                        {"name": "nova-linux-x86_64-1.2.4.zip", "url": "https://api.example/legacy-1.2.4"},
                    ],
                },
                {
                    "tag_name": "linux-v1.2.4",
                    "draft": False,
                    "prerelease": False,
                    "published_at": "2026-12-10T09:00:00Z",
                    "assets": [
                        {"name": "nova-linux-x86_64-1.2.4.zip", "url": "https://api.example/linux-1.2.4"},
                        {"name": "nova-macos-aarch64-1.2.4.zip", "url": "https://api.example/wrong-scope"},
                    ],
                },
                {
                    "tag_name": "macos-v1.2.4",
                    "draft": False,
                    "prerelease": False,
                    "published_at": "2026-12-10T09:30:00Z",
                    "assets": [
                        {"name": "nova-macos-aarch64-1.2.4.zip", "url": "https://api.example/macos-1.2.4"},
                    ],
                },
                {
                    "tag_name": "linux-v1.2.6",
                    "draft": False,
                    "prerelease": False,
                    "assets": [{"name": "nova-linux-x86_64-1.2.6.zip", "url": "https://api.example/future"}],
                },
            ]
            page2 = [
                {
                    "tag_name": "v1.2.3",
                    "draft": False,
                    "prerelease": False,
                    "published_at": "2026-12-09T08:00:00Z",
                    "assets": [
                        {"name": "nova-linux-x86_64-1.2.3.zip", "url": "https://api.example/linux-1.2.3"},
                    ],
                },
                {
                    "tag_name": "v1.2.2",
                    "draft": False,
                    "prerelease": False,
                    "published_at": "2026-12-08T08:00:00Z",
                    "assets": [
                        {"name": "nova-linux-x86_64-1.2.2.zip", "url": "https://api.example/legacy-linux-1.2.2"},
                        {"name": "nova-macos-aarch64-1.2.2.zip", "url": "https://api.example/legacy-mac-1.2.2"},
                    ],
                },
            ]
            routes = {
                "https://api.example/repos/owner/nova/releases?per_page=100": lambda _r: FakeHTTPResponse(
                    json.dumps(page1).encode(),
                    headers={"Link": '<https://api.example/repos/owner/nova/releases?per_page=100&page=2>; rel="next"'},
                ),
                "https://api.example/repos/owner/nova/releases?per_page=100&page=2": lambda _r: FakeHTTPResponse(
                    json.dumps(page2).encode()
                ),
                **{url: (lambda data: lambda _r: FakeHTTPResponse(data))(data) for url, data in assets.items()},
            }
            opener = FakeOpener(routes)
            manifest = gd.generate_deltas(
                version="1.2.5",
                channel="release",
                assets_dir=assets_dir,
                out_dir=root / "out",
                delta_bin=delta_bin,
                max_prev=5,
                github_repo="owner/nova",
                api_base="https://api.example",
                opener=opener,
            )
            linux = manifest["platforms"]["linux-x86_64"]
            macos = manifest["platforms"]["macos-aarch64"]
            self.assertEqual([d["fromVersion"] for d in linux["deltas"]], ["1.2.4", "1.2.3", "1.2.2"])
            self.assertEqual([d["fromVersion"] for d in macos["deltas"]], ["1.2.4", "1.2.2"])
            self.assertNotIn("windows-x86_64", manifest["platforms"])
            requested = [req.full_url for req in opener.requests]
            self.assertIn("https://api.example/linux-1.2.4", requested)
            self.assertNotIn("https://api.example/legacy-1.2.4", requested)
            self.assertNotIn("https://api.example/wrong-scope", requested)
            self.assertNotIn("https://api.example/future", requested)

    def test_prior_quota_is_per_platform(self):
        def make_releases():
            out = []
            # Newer versions only have Linux zips; older unified v1.2.2 carries macOS aarch64.
            for minor in (5, 4, 3):
                out.append({
                    "tag_name": f"linux-v1.2.{minor}",
                    "draft": False,
                    "prerelease": False,
                    "published_at": f"2026-12-0{minor}T00:00:00Z",
                    "assets": [{"name": f"nova-linux-x86_64-1.2.{minor}.zip", "url": f"https://api.example/l{minor}"}],
                })
            out.append({
                "tag_name": "v1.2.2",
                "draft": False,
                "prerelease": False,
                "published_at": "2026-12-02T00:00:00Z",
                "assets": [
                    {"name": "nova-linux-x86_64-1.2.2.zip", "url": "https://api.example/l2"},
                    {"name": "nova-macos-aarch64-1.2.2.zip", "url": "https://api.example/m2"},
                ],
            })
            return out

        opener = FakeOpener({
            "https://api.example/repos/owner/nova/releases?per_page=100": lambda _r: FakeHTTPResponse(json.dumps(make_releases()).encode()),
        })
        priors = gd.discover_prior_releases_github(
            "owner/nova", "release", "1.2.6", 2,
            api_base="https://api.example", opener=opener,
            platform_keys={"linux-x86_64", "macos-aarch64"},
        )
        self.assertEqual([p.version for p in priors], ["1.2.5", "1.2.4", "1.2.2"])
        self.assertIn("linux-x86_64", priors[0].assets)
        self.assertIn("linux-x86_64", priors[1].assets)
        self.assertEqual(set(priors[2].assets), {"macos-aarch64"})

    def test_legacy_unified_release_fills_missing_arch_but_not_dedicated_assets(self):
        # Dedicated macOS Release only carries arm64; unified main Release also has x86_64.
        releases = [
            {
                "tag_name": "v1.2.4",
                "draft": False,
                "prerelease": False,
                "published_at": "2026-12-10T08:00:00Z",
                "assets": [
                    {"name": "nova-1.2.4.zip", "url": "https://api.example/win-1.2.4"},
                    {"name": "nova-macos-aarch64-1.2.4.zip", "url": "https://api.example/legacy-arm"},
                    {"name": "nova-macos-x86_64-1.2.4.zip", "url": "https://api.example/legacy-intel"},
                ],
            },
            {
                "tag_name": "macos-v1.2.4",
                "draft": False,
                "prerelease": False,
                "published_at": "2026-12-10T09:00:00Z",
                "assets": [
                    {"name": "nova-macos-aarch64-1.2.4.zip", "url": "https://api.example/dedicated-arm"},
                ],
            },
        ]
        opener = FakeOpener({
            "https://api.example/repos/owner/nova/releases?per_page=100": lambda _r: FakeHTTPResponse(json.dumps(releases).encode()),
        })
        priors = gd.discover_prior_releases_github(
            "owner/nova", "release", "1.2.5", 5,
            api_base="https://api.example", opener=opener,
            platform_keys={"macos-aarch64", "macos-x86_64"},
        )
        self.assertEqual(len(priors), 1)
        assets = priors[0].assets
        self.assertEqual(assets["macos-aarch64"].api_url, "https://api.example/dedicated-arm")
        self.assertEqual(assets["macos-x86_64"].api_url, "https://api.example/legacy-intel")
        self.assertNotIn("windows-x86_64", assets)


if __name__ == "__main__":
    unittest.main()
