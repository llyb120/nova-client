"""Offline macOS release-gate regressions. No real uploads or Mac binaries."""
from __future__ import annotations

import copy
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile

import generate_deltas as delta
import macos_release_guard as guard
import release_notes as notes


VERSION = "0.1.999"
RUN = "123456"


def git(root, *args):
    return subprocess.check_output(["git", "-C", str(root), *args], text=True, stderr=subprocess.STDOUT).strip()


def init_repo(root):
    root.mkdir()
    git(root, "init", "-q")
    (root / "src-tauri").mkdir()
    guard.write_json(root / "src-tauri" / "tauri.conf.json", {"version": VERSION})
    git(root, "add", "src-tauri/tauri.conf.json")
    git(root, "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
        "commit", "-qm", "synthetic source")
    return git(root, "rev-parse", "HEAD")


def fake_native_files(root, arch, *, binary_arch=None):
    names = guard.package_names(VERSION, arch)
    zip_path = root / "release" / names["zip"]
    zip_path.parent.mkdir(parents=True, exist_ok=True)
    cpu = 0x0100000C if (binary_arch or arch) == "aarch64" else 0x01000007
    with zipfile.ZipFile(zip_path, "w") as z:
        z.writestr("Nova", struct.pack("<III", 0xFEEDFACF, cpu, 0) + b"synthetic Mach-O header")
    dmg_path = root / "src-tauri" / "target" / f"{arch}-apple-darwin" / "release" / "bundle" / "dmg" / names["dmg"]
    dmg_path.parent.mkdir(parents=True, exist_ok=True)
    dmg_path.write_bytes(b"synthetic non-mountable DMG: " + arch.encode())
    return zip_path, dmg_path


def manifest(root, channel):
    # The same production generator used in the workflows, without any
    # previous-release HTTP lookups or native delta process.
    return delta.generate_deltas(version=VERSION, channel=channel, assets_dir=root,
                                 out_dir=root / "deltas", max_prev=0)


class FakeGithub:
    """Minimal GitHub state: immutable published tags, draft asset writes,
    and exact remote SHA-256 metadata/readback. No network or auth."""
    def __init__(self):
        self.releases = {}
        self.data = {}
        self.tags = {}
        self.writes = []
        self.interrupt_after = None
        self.source_sha = None

    def matches(self, tag):
        return [copy.deepcopy(r) for r in self.releases.values() if r["tag_name"] == tag]

    def get(self, rid):
        return copy.deepcopy(self.releases[rid])

    def tag_commit_optional(self, tag):
        return self.tags.get(tag)

    def tag_commit(self, tag):
        commit = self.tag_commit_optional(tag)
        guard.require(commit is not None, "tag absent")
        return commit

    def same_tree_source(self, tag, target_sha):
        assert tag == f"dev-v{VERSION}" and guard.valid_sha(target_sha)
        if self.source_sha is None:
            raise guard.GateError("source tree mismatch")
        return self.source_sha

    def download(self, tag, desc, directory):
        matches = [r for r in self.releases.values() if r["tag_name"] == tag and not r["draft"]]
        assert len(matches) == 1
        path = directory / desc["name"]
        path.write_bytes(self.data[matches[0]["id"]][desc["name"]])
        guard.local_matches(path, desc)
        return path

    def create(self, tag, sha, channel, version):
        # GitHub can create an abandoned second draft even if an immutable
        # tag exists; the guard, not this fake API, must prevent that.
        rid = len(self.releases) + 1
        self.releases[rid] = {"id": rid, "tag_name": tag, "target_commitish": sha,
                              "draft": True, "assets": []}
        self.data[rid] = {}
        self.writes.append(("create", rid, tag))
        return self.get(rid)

    def upload(self, rid, path):
        release = self.releases[rid]
        assert release["draft"]
        assert path.name not in self.data[rid], "no clobber permitted"
        d = guard.describe(path)
        self.data[rid][path.name] = path.read_bytes()
        release["assets"].append({"name": path.name, "size": d["size"], "state": "uploaded",
                                  "digest": "sha256:" + d["sha256"]})
        self.writes.append(("upload", rid, path.name))
        if self.interrupt_after == len([w for w in self.writes if w[0] == "upload"]):
            # Write happened, but transport failed before publisher received
            # acknowledgement. A valid replay must read it back, not upload again.
            raise guard.GateError("simulated interrupted upload acknowledgement")

    def publish(self, rid, channel, version, notes_body=None):
        release = self.releases[rid]
        assert release["draft"]
        assert not any(r["id"] != rid and not r["draft"] and r["tag_name"] == release["tag_name"]
                       for r in self.releases.values()), "immutable published release already exists"
        release["draft"] = False
        if notes_body is not None:
            release["body"] = notes_body
        # Official GitHub behavior: an existing tag takes precedence;
        # target_commitish does not retarget an existing tag on publish.
        self.tags.setdefault(release["tag_name"], release["target_commitish"])
        self.writes.append(("publish", rid))
        return self.get(rid)

    def legacy_published(self, root, sha, arches):
        tag = guard.tag_for(VERSION, "develop")
        rid = self.create(tag, sha, "develop", VERSION)["id"]
        # Model actual older publisher outcome: generated full-only manifest
        # for one or both arches, no new build receipt.
        for arch in arches:
            for name in guard.package_names(VERSION, arch).values():
                self.upload(rid, root / name)
        self.upload(rid, root / "deltas" / guard.MANIFEST)
        self.publish(rid, "develop", VERSION)
        self.writes.clear()
        return rid


class MacReleaseSafety(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.repo = self.root / "source"
        self.sha = init_repo(self.repo)
        self.incoming = self.root / "incoming"
        self.out = self.root / "bundle"

    def stage(self, arch, *, run=RUN, channel="develop", binary_arch=None):
        zip_path, dmg_path = fake_native_files(self.repo, arch, binary_arch=binary_arch)
        dest = self.incoming / guard.artifact_name(VERSION, channel, arch)
        guard.stage_build(self.repo, dest, VERSION, self.sha, channel, run, arch)
        return dest, zip_path, dmg_path

    def complete(self):
        self.stage("aarch64")
        self.stage("x86_64")
        guard.collect(self.incoming, self.out, VERSION, self.sha, "develop", RUN)
        manifest(self.out, "develop")
        return self.out

    def legacy(self, arches):
        root = self.root / "legacy"
        root.mkdir()
        for arch in arches:
            zip_path, dmg_path = fake_native_files(self.repo, arch)
            shutil.copyfile(zip_path, root / zip_path.name)
            shutil.copyfile(dmg_path, root / dmg_path.name)
        manifest(root, "develop")
        return root

    def test_both_arches_exact_receipts_reach_full_real_manifest(self):
        self.complete()
        expected, _ = guard.local_publish_files(self.out, VERSION, self.sha, "develop")
        self.assertEqual(set(expected), {guard.RECEIPT, guard.MANIFEST, *guard.package_names(VERSION, "aarch64").values(),
                                         *guard.package_names(VERSION, "x86_64").values()})
        m = guard.read_json(self.out / "deltas" / guard.MANIFEST)
        self.assertEqual(set(m["platforms"]), {"macos-aarch64", "macos-x86_64"})

    def test_real_collect_cli_rejects_partial_arch_and_no_draft_input(self):
        self.stage("x86_64")
        cli = Path(guard.__file__).resolve()
        result = subprocess.run([sys.executable, str(cli), "collect", "--root", str(self.incoming),
                                 "--out", str(self.out), "--version", VERSION, "--sha", self.sha,
                                 "--channel", "develop", "--run-id", RUN], capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing aarch64", result.stderr)
        self.assertFalse(self.out.exists())
        self.stage("aarch64")
        result = subprocess.run([sys.executable, str(cli), "collect", "--root", str(self.incoming),
                                 "--out", str(self.out), "--version", VERSION, "--sha", self.sha,
                                 "--channel", "develop", "--run-id", RUN], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.out / guard.RECEIPT).exists())

    def test_version_sha_run_arch_and_bytes_mismatch_fail_closed(self):
        a, _, _ = self.stage("aarch64")
        self.stage("x86_64")
        path = a / "receipt.json"
        original = guard.read_json(path)
        for key, value in [("sha", "f" * 40), ("version", "0.1.998"), ("runId", "987"),
                           ("arch", "x86_64"), ("channel", "release")]:
            with self.subTest(key=key):
                altered = dict(original, **{key: value})
                guard.write_json(path, altered)
                with self.assertRaises(guard.GateError):
                    guard.collect(self.incoming, self.out, VERSION, self.sha, "develop", RUN)
                self.assertFalse(self.out.exists())
        guard.write_json(path, original)
        dmg = a / guard.package_names(VERSION, "aarch64")["dmg"]
        dmg.write_bytes(b"changed after receipt")
        with self.assertRaises(guard.GateError):
            guard.collect(self.incoming, self.out, VERSION, self.sha, "develop", RUN)
        self.assertFalse(self.out.exists())

    def test_native_stage_missing_dmg_wrong_executable_and_checkout_denied(self):
        _, dmg = fake_native_files(self.repo, "aarch64")
        dmg.unlink()
        with self.assertRaises(guard.GateError):
            guard.stage_build(self.repo, self.out, VERSION, self.sha, "develop", RUN, "aarch64")
        self.assertFalse(self.out.exists())
        fake_native_files(self.repo, "aarch64", binary_arch="x86_64")
        with self.assertRaises(ValueError):
            guard.stage_build(self.repo, self.out, VERSION, self.sha, "develop", RUN, "aarch64")
        self.assertFalse(self.out.exists())
        with self.assertRaises(guard.GateError):
            guard.stage_build(self.repo, self.out, VERSION, "f" * 40, "develop", RUN, "aarch64")
        self.assertFalse(self.out.exists())

    def test_invalid_manifest_and_wrong_executable_digest_never_create_draft(self):
        self.complete()
        path = self.out / "deltas" / guard.MANIFEST
        original = guard.read_json(path)
        for kind in ("partial", "checksum", "executable", "wrong-version", "missing-patch"):
            with self.subTest(kind=kind):
                m = copy.deepcopy(original)
                arm = m["platforms"]["macos-aarch64"]
                if kind == "partial":
                    m["platforms"].pop("macos-aarch64")
                elif kind == "checksum":
                    arm["full"]["sha256"] = "0" * 64
                elif kind == "executable":
                    arm["full"]["exeSha256"] = "a" * 64
                elif kind == "wrong-version":
                    m["version"] = "0.1.998"
                else:
                    arm["deltas"] = [{
                        "asset": f"nova-macos-aarch64-delta-0.1.998-to-{VERSION}.patch",
                        "fromVersion": "0.1.998", "toSha256": arm["full"]["exeSha256"],
                        "toSize": arm["full"]["exeSize"], "fromSha256": "b" * 64,
                        "size": 12, "sha256": "0" * 64,
                    }]
                guard.write_json(path, m)
                api = FakeGithub()
                with self.assertRaises(guard.GateError):
                    guard.publish(api, self.out, VERSION, self.sha, "develop")
                self.assertEqual(api.writes, [])

    def test_publish_once_complete_then_rerun_read_only(self):
        self.complete()
        api = FakeGithub()
        guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertEqual(len([w for w in api.writes if w[0] == "create"]), 1)
        self.assertEqual(len([w for w in api.writes if w[0] == "upload"]), 6)
        self.assertEqual(len([w for w in api.writes if w[0] == "publish"]), 1)
        previous = copy.deepcopy(api.writes)
        self.assertFalse(guard.preflight(api, VERSION, self.sha, "develop"))
        guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertEqual(previous, api.writes)

    def test_canonical_notes_publish_exact_verified_manifest_and_retry(self):
        self.complete()
        path = self.out / "deltas" / guard.MANIFEST
        e = notes.fallback_entry(VERSION, self.sha, ("0.1.998", "a" * 40))
        e["rangeComplete"] = True
        e["summaries"] = [{"pr": 42, "lines": ["改善更新界面"]}]
        history = notes.history_with("develop", e)
        self.assertTrue(notes.attach_notes(path, "develop", VERSION, history))
        api = FakeGithub()
        guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertEqual(api.data[1][guard.MANIFEST], path.read_bytes())
        self.assertEqual(api.releases[1]["body"], notes.render_body(history))
        old = copy.deepcopy(api.writes)
        guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertEqual(api.writes, old)

    def test_interrupted_upload_resumes_single_same_sha_draft(self):
        self.complete()
        api = FakeGithub()
        api.interrupt_after = 2
        with self.assertRaises(guard.GateError):
            guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertTrue(api.releases[1]["draft"])
        self.assertEqual(len(api.releases), 1)
        self.assertEqual(len(api.releases[1]["assets"]), 2)
        api.interrupt_after = None
        guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertFalse(api.releases[1]["draft"])
        self.assertEqual(len(api.releases), 1)
        uploads = [w[2] for w in api.writes if w[0] == "upload"]
        self.assertEqual(len(uploads), 6)
        self.assertEqual(len(set(uploads)), 6)

    def test_conflicting_draft_and_wrong_target_never_mutated(self):
        self.complete()
        api = FakeGithub()
        api.interrupt_after = 1
        with self.assertRaises(guard.GateError):
            guard.publish(api, self.out, VERSION, self.sha, "develop")
        api.interrupt_after = None
        api.releases[1]["assets"][0]["digest"] = "sha256:" + "f" * 64
        previous = copy.deepcopy(api.writes)
        with self.assertRaises(guard.GateError):
            guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertEqual(api.writes, previous)
        api.releases[1]["target_commitish"] = "f" * 40
        with self.assertRaises(guard.GateError):
            guard.preflight(api, VERSION, self.sha, "develop")
        self.assertEqual(api.writes, previous)

    def test_historical_partial_immutable_and_abandoned_draft_are_never_republished(self):
        # Observed 0.1.969: one architecture. Observed 0.1.968 rerun:
        # duplicate draft after a partial immutable tag had been published.
        api = FakeGithub()
        legacy = self.legacy(("x86_64",))
        rid = api.legacy_published(legacy, self.sha, ("x86_64",))
        api.create(guard.tag_for(VERSION, "develop"), self.sha, "develop", VERSION)
        api.writes.clear()
        with self.assertRaises(guard.GateError):
            guard.preflight(api, VERSION, self.sha, "develop")
        api.source_sha = self.sha
        with self.assertRaises(guard.GateError):
            guard.promote(api, f"dev-v{VERSION}", self.out, VERSION, "b" * 40)
        self.assertEqual(api.writes, [])
        self.assertFalse(api.releases[rid]["draft"])
        self.assertTrue(api.releases[rid + 1]["draft"])
        self.assertFalse(self.out.exists())

    def test_legacy_full_promotes_only_verified_manifest_and_packages(self):
        api = FakeGithub()
        legacy = self.legacy(guard.ARCHES)
        rid = api.legacy_published(legacy, self.sha, guard.ARCHES)
        api.source_sha = self.sha
        self.assertFalse(guard.preflight(api, VERSION, self.sha, "develop"))
        target = "b" * 40
        guard.promote(api, f"dev-v{VERSION}", self.out, VERSION, target)
        receipt = guard.read_json(self.out / guard.RECEIPT)
        self.assertEqual(receipt["source"]["kind"], "legacy-promoted-release")
        self.assertNotIn("runId", receipt["source"])
        self.assertEqual(receipt["source"]["releaseId"], rid)
        self.assertEqual(api.writes, [], "source promotion is read-only")
        manifest(self.out, "release")
        guard.publish(api, self.out, VERSION, target, "release")
        self.assertFalse(api.releases[rid+1]["draft"])
        self.assertEqual(api.tags[guard.tag_for(VERSION,"release")], target)

    def test_new_complete_dev_release_provenance_and_tampered_remote_assets(self):
        self.complete()
        api = FakeGithub()
        guard.publish(api, self.out, VERSION, self.sha, "develop")
        api.source_sha = self.sha
        before = copy.deepcopy(api.writes)
        promoted = self.root / "promoted"
        guard.promote(api, f"dev-v{VERSION}", promoted, VERSION, "b" * 40)
        receipt = guard.read_json(promoted / guard.RECEIPT)
        self.assertEqual(receipt["source"]["kind"], "promoted-release")
        self.assertEqual(receipt["source"]["runId"], RUN)
        self.assertTrue(guard.valid_hash(receipt["source"]["receiptSha256"]))
        self.assertEqual(api.writes, before)
        name = guard.package_names(VERSION,"aarch64")["zip"]
        next(a for a in api.releases[1]["assets"] if a["name"] == name)["digest"] = "sha256:" + "f" * 64
        with self.assertRaises(guard.GateError):
            guard.preflight(api, VERSION, self.sha, "develop")
        self.assertEqual(api.writes, before)


    def test_readback_requires_every_uploaded_asset_before_patch(self):
        self.complete()

        class MissingReadback(FakeGithub):
            broken = True
            def get(self, rid):
                record = super().get(rid)
                if self.broken and len(record["assets"]) == 6:
                    record["assets"].pop()
                return record

        api = MissingReadback()
        with self.assertRaises(guard.GateError):
            guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertTrue(api.releases[1]["draft"])
        self.assertEqual(len(api.releases[1]["assets"]), 6)
        self.assertEqual(len([w for w in api.writes if w[0] == "publish"]), 0)
        api.broken = False
        guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertEqual(len([w for w in api.writes if w[0] == "upload"]), 6)
        self.assertFalse(api.releases[1]["draft"])

    def test_published_both_zips_but_missing_dmg_or_wrong_tag_is_read_only_failure(self):
        complete = self.legacy(guard.ARCHES)
        api = FakeGithub()
        rid = api.legacy_published(complete, self.sha, guard.ARCHES)
        # Missing DMG is distinct from a missing update ZIP.
        dmg_name = guard.package_names(VERSION, "x86_64")["dmg"]
        assets = copy.deepcopy(api.releases[rid]["assets"])
        api.releases[rid]["assets"] = [a for a in assets if a["name"] != dmg_name]
        with self.assertRaises(guard.GateError):
            guard.preflight(api, VERSION, self.sha, "develop")
        self.assertEqual(api.writes, [])
        api.releases[rid]["assets"] = assets
        api.tags[guard.tag_for(VERSION, "develop")] = "f" * 40
        with self.assertRaises(guard.GateError):
            guard.preflight(api, VERSION, self.sha, "develop")
        self.assertEqual(api.writes, [])

    def test_release_lookup_accepts_paginated_compact_or_pretty_json_objects(self):
        from unittest.mock import patch
        api = guard.Github("fixture/not-a-live-repo")
        tag = guard.tag_for(VERSION, "develop")
        values = [dict(id=1, draft=False, tag_name=tag), dict(id=2, draft=True, tag_name=tag)]
        import json
        raw = json.dumps(values[0], indent=2) + "\n" + json.dumps(values[1]) + "\n"
        with patch.object(guard, "command", return_value=raw) as mock:
            self.assertEqual(api.matches(tag), values)
            self.assertIn("--paginate", mock.call_args.args[0])
            self.assertIn("--jq", mock.call_args.args[0])
        with patch.object(guard, "command", return_value=json.dumps(dict(id=3,tag_name="unrelated"))):
            with self.assertRaises(guard.GateError):
                api.matches(tag)


    def test_wrong_bare_tag_or_same_target_draft_blocks_all_writes(self):
        self.complete()
        tag = guard.tag_for(VERSION, "develop")
        for draft in (False, True):
            with self.subTest(draft=draft):
                api = FakeGithub()
                api.tags[tag] = "f" * 40
                if draft:
                    api.create(tag, self.sha, "develop", VERSION)
                    api.writes.clear()
                with self.assertRaises(guard.GateError):
                    guard.publish(api, self.out, VERSION, self.sha, "develop")
                self.assertEqual(api.writes, [], "wrong existing tag must be caught before any write")
                self.assertEqual(api.tags[tag], "f" * 40)
                self.assertTrue(all(r["draft"] for r in api.releases.values()))

    def test_same_sha_existing_bare_tag_can_publish_complete_release(self):
        self.complete()
        api = FakeGithub()
        tag = guard.tag_for(VERSION, "develop")
        api.tags[tag] = self.sha
        guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertEqual(api.tags[tag], self.sha)
        self.assertEqual(len([w for w in api.writes if w[0] == "publish"]), 1)

    def test_tag_read_failure_is_not_absence_and_never_writes(self):
        self.complete()

        class UnreadableTag(FakeGithub):
            def tag_commit_optional(self, tag):
                raise guard.GateError("simulated git ls-remote transport error")

        api = UnreadableTag()
        with self.assertRaises(guard.GateError):
            guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertEqual(api.writes, [])

    def test_tag_changes_after_preflight_or_create_prevents_further_writes(self):
        self.complete()

        class MoveAfterPreflight(FakeGithub):
            lookups = 0
            def matches(self, tag):
                self.lookups += 1
                if self.lookups == 2:
                    self.tags[tag] = "f" * 40
                return super().matches(tag)

        api = MoveAfterPreflight()
        with self.assertRaises(guard.GateError):
            guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertEqual(api.writes, [], "repeat tag check required before draft creation")

        class MoveDuringCreate(FakeGithub):
            def create(self, tag, sha, channel, version):
                draft = super().create(tag, sha, channel, version)
                self.tags[tag] = "f" * 40
                return draft

        api = MoveDuringCreate()
        with self.assertRaises(guard.GateError):
            guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertEqual([w[0] for w in api.writes], ["create"], "wrong tag must prevent first asset upload")
        self.assertTrue(api.releases[1]["draft"])

    def test_tag_changes_before_irreversible_patch_keep_draft_private(self):
        self.complete()

        class MoveAfterUploads(FakeGithub):
            def get(self, rid):
                record = super().get(rid)
                if record["draft"] and len(record["assets"]) == 6:
                    self.tags[record["tag_name"]] = "f" * 40
                return record

        api = MoveAfterUploads()
        with self.assertRaises(guard.GateError):
            guard.publish(api, self.out, VERSION, self.sha, "develop")
        self.assertEqual(len(api.releases[1]["assets"]), 6)
        self.assertTrue(api.releases[1]["draft"])
        self.assertFalse(any(w[0] == "publish" for w in api.writes),
                         "tag changed before PATCH; never publish wrong commit")

    def test_optional_tag_query_strictly_distinguishes_absent_annotated_and_malformed(self):
        from unittest.mock import patch
        api = guard.Github("fixture/not-a-live-repo")
        tag = guard.tag_for(VERSION, "develop")
        ref = f"refs/tags/{tag}"
        with patch.object(guard, "command", return_value=""):
            self.assertIsNone(api.tag_commit_optional(tag))
            with self.assertRaises(guard.GateError):
                api.tag_commit(tag)
        with patch.object(guard, "command", return_value=f"{self.sha}\t{ref}\n"):
            self.assertEqual(api.tag_commit_optional(tag), self.sha)
        with patch.object(guard, "command",
                          return_value=f"{'a'*40}\t{ref}\n{self.sha}\t{ref}^{{}}\n"):
            self.assertEqual(api.tag_commit_optional(tag), self.sha)
        for malformed in [
            f"invalid\t{ref}\n",
            f"{self.sha}\t{ref}^{{}}\n",
            f"{self.sha}\trefs/tags/some-other-tag\n",
            f"{self.sha}\t{ref}\n{'f'*40}\t{ref}\n",
            "not a tab-separated response",
        ]:
            with self.subTest(malformed=malformed), patch.object(guard, "command", return_value=malformed):
                with self.assertRaises(guard.GateError):
                    api.tag_commit_optional(tag)
        with patch.object(guard, "command", side_effect=guard.GateError("read failed")):
            with self.assertRaises(guard.GateError):
                api.tag_commit_optional(tag)

    def test_actual_git_same_tree_proof_accepts_equivalent_commit_rejects_different_tree(self):
        # Local repositories/tags solely in TempDirectory, no remote service.
        source = self.root / "synthetic-origin"
        source_sha = init_repo(source)
        git(source, "tag", f"dev-v{VERSION}")
        git(self.repo, "remote", "add", "origin", str(source))
        # Make a distinct target commit with the same content/tree.
        git(self.repo, "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
            "commit", "--allow-empty", "-qm", "promotion")
        target = git(self.repo, "rev-parse", "HEAD")
        earlier = Path.cwd()
        os.chdir(self.repo)
        try:
            api = guard.Github("fixture/not-a-live-repo")
            self.assertEqual(api.same_tree_source(f"dev-v{VERSION}", target), source_sha)
            (self.repo / "extra.txt").write_text("different code", encoding="utf-8")
            git(self.repo,"add","extra.txt")
            git(self.repo,"-c","user.name=Fixture","-c","user.email=fixture@example.invalid","commit","-qm","different")
            with self.assertRaises(guard.GateError):
                api.same_tree_source(f"dev-v{VERSION}", git(self.repo,"rev-parse","HEAD"))
        finally:
            os.chdir(earlier)


if __name__ == "__main__":
    unittest.main()
