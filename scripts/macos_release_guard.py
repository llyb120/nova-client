#!/usr/bin/env python3
"""Fail-closed macOS-only build receipt and immutable release gate.

Run only after successful native build/package or when consuming a published
develop release. No tag creation/deletion, asset replacement, or release
deletion. Windows/Linux retain their independent existing publishers.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import zipfile

from package import validate_mach_o_image
from release_notes import manifest_notes, render_body

ARCHES = ("aarch64", "x86_64")
CHANNELS = ("develop", "release")
RECEIPT = "macos-build-receipts.json"
MANIFEST = "update-manifest.json"


class GateError(RuntimeError):
    pass


def require(ok, message):
    if not ok:
        raise GateError(message)


def valid_sha(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None


def valid_hash(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def positive_int(value):
    return type(value) is int and value > 0


def valid_run(value):
    return isinstance(value, str) and re.fullmatch(r"[1-9][0-9]*", value) is not None


def identity(version, sha, channel):
    require(re.fullmatch(r"\d+\.\d+\.\d+", version) is not None, "invalid reserved version")
    require(valid_sha(sha), "invalid exact commit SHA")
    require(channel in CHANNELS, "invalid release channel")


def platform(arch):
    require(arch in ARCHES, f"unsupported macOS architecture: {arch}")
    return f"macos-{arch}"


def package_names(version, arch):
    return {
        "zip": f"nova-{platform(arch)}-{version}.zip",
        "dmg": f"Nova_{version}_{'aarch64' if arch == 'aarch64' else 'x64'}.dmg",
    }


def tag_for(version, channel):
    return f"macos-{'dev-' if channel == 'develop' else ''}v{version}"


def artifact_name(version, channel, arch):
    return f"macos-bundle-{channel}-{version}-{platform(arch)}"


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def describe(path):
    require(path.is_file() and not path.is_symlink(), f"missing regular artifact: {path.name}")
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            digest.update(chunk)
            size += len(chunk)
    require(size > 0, f"empty artifact: {path.name}")
    return {"name": path.name, "size": size, "sha256": digest.hexdigest()}


def check_desc(desc, name):
    require(isinstance(desc, dict) and desc.get("name") == name
            and positive_int(desc.get("size")) and valid_hash(desc.get("sha256")),
            f"invalid or mismatched receipt: {name}")
    return {k: desc[k] for k in ("name", "size", "sha256")}


def local_matches(path, desc):
    require(describe(path) == check_desc(desc, path.name), f"artifact bytes mismatch: {path.name}")


def package_descriptions(version, arch, data):
    return {kind: check_desc(data.get(kind), name) for kind, name in package_names(version, arch).items()}


def check_zip(path, arch, *, full=None):
    # package.py already validates the native build output. Recheck the
    # actual named Mach-O member, not just a caller-supplied filename.
    with zipfile.ZipFile(path) as z:
        require(z.namelist() == ["Nova"], f"unexpected update ZIP members: {path.name}")
        with z.open("Nova") as binary:
            head = binary.read(4096)
            validate_mach_o_image(head, f"{arch}-apple-darwin")
            if full is not None:
                digest = hashlib.sha256(head)
                size = len(head)
                for chunk in iter(lambda: binary.read(1024 * 1024), b""):
                    digest.update(chunk)
                    size += len(chunk)
                require(size == full["exeSize"] and digest.hexdigest() == full["exeSha256"],
                        f"manifest executable bytes mismatch: {arch}")


def stage_build(root, out, version, sha, channel, run_id, arch):
    identity(version, sha, channel)
    require(valid_run(run_id), "missing workflow run ID")
    require(command(["git", "-C", str(root), "rev-parse", "HEAD"]).strip() == sha,
            "native build checkout does not match workflow commit")
    require(read_json(root / "src-tauri" / "tauri.conf.json").get("version") == version,
            "native build configuration does not match reserved version")
    names = package_names(version, arch)
    files = {
        "zip": root / "release" / names["zip"],
        "dmg": root / "src-tauri" / "target" / f"{arch}-apple-darwin" / "release" / "bundle" / "dmg" / names["dmg"],
    }
    # Called after BOTH native build + packaging succeeded. A partial upload
    # cannot be written as a valid architecture receipt.
    desc = {kind: describe(path) for kind, path in files.items()}
    check_zip(files["zip"], arch)
    out.mkdir(parents=True, exist_ok=False)
    for kind, path in files.items():
        dest = out / names[kind]
        shutil.copyfile(path, dest)
        local_matches(dest, desc[kind])
    write_json(out / "receipt.json", {
        "schemaVersion": 1, "version": version, "sha": sha, "channel": channel,
        "runId": run_id, "arch": arch, "files": desc,
    })


def combined_receipt(version, sha, channel, source, packages):
    return {"schemaVersion": 1, "version": version, "publishSha": sha,
            "channel": channel, "source": source, "platforms": packages}


def receipt_packages(receipt, version, sha, channel):
    identity(version, sha, channel)
    require(receipt.get("schemaVersion") == 1 and receipt.get("version") == version
            and receipt.get("publishSha") == sha and receipt.get("channel") == channel,
            "combined receipt does not match exact publication identity")
    source = receipt.get("source") or {}
    require(valid_sha(source.get("sha")), "missing receipt source SHA")
    if source.get("kind") == "build":
        require(source.get("sha") == sha and source.get("channel") == channel
                and valid_run(source.get("runId")), "invalid native build provenance")
    else:
        require(source.get("kind") in ("promoted-release", "legacy-promoted-release")
                and channel == "release" and source.get("channel") == "develop"
                and source.get("tag") == tag_for(version, "develop")
                and positive_int(source.get("releaseId")), "invalid promotion provenance")
        if source["kind"] == "promoted-release":
            require(valid_run(source.get("runId")) and valid_hash(source.get("receiptSha256")),
                    "missing promoted build receipt proof")
    packages = receipt.get("platforms") or {}
    require(set(packages) == set(ARCHES), "both architecture receipts required")
    return {arch: package_descriptions(version, arch, packages[arch]) for arch in ARCHES}


def collect(root, out, version, sha, channel, run_id):
    identity(version, sha, channel)
    require(valid_run(run_id), "missing workflow run ID")
    packages = {}
    for arch in ARCHES:
        stage = root / artifact_name(version, channel, arch)
        require(stage.is_dir(), f"missing {arch} artifact; retry the failed macOS build")
        receipt = read_json(stage / "receipt.json")
        require(receipt.get("schemaVersion") == 1 and receipt.get("version") == version
                and receipt.get("sha") == sha and receipt.get("channel") == channel
                and receipt.get("runId") == run_id and receipt.get("arch") == arch,
                f"{arch} receipt belongs to another build, version, or architecture")
        packages[arch] = package_descriptions(version, arch, receipt.get("files") or {})
        expected = {"receipt.json", *package_names(version, arch).values()}
        require({p.name for p in stage.iterdir()} == expected, f"unexpected {arch} artifact files")
        for desc in packages[arch].values():
            local_matches(stage / desc["name"], desc)
        check_zip(stage / packages[arch]["zip"]["name"], arch)
    # No local publish bundle is even created until both sides validate.
    out.mkdir(parents=True, exist_ok=False)
    for arch in ARCHES:
        stage = root / artifact_name(version, channel, arch)
        for desc in packages[arch].values():
            shutil.copyfile(stage / desc["name"], out / desc["name"])
            local_matches(out / desc["name"], desc)
    write_json(out / RECEIPT, combined_receipt(
        version, sha, channel, {"kind": "build", "sha": sha, "channel": channel, "runId": run_id}, packages))


def flatten_packages(packages):
    return {d["name"]: d for arch in ARCHES for d in packages[arch].values()}


def manifest_files(manifest, version, channel, packages):
    require(manifest.get("schemaVersion") == 1 and manifest.get("version") == version
            and manifest.get("channel") == channel and manifest.get("algorithm") == "bsdiff40",
            "update manifest does not match reserved version/channel")
    platforms = manifest.get("platforms") or {}
    require(set(platforms) == {platform(a) for a in ARCHES}, "update manifest does not cover both macOS architectures")
    files = flatten_packages(packages)
    for arch in ARCHES:
        entry = platforms[platform(arch)]
        full = entry.get("full") or {}
        zip_desc = packages[arch]["zip"]
        require(entry.get("assetPrefix") == f"nova-{platform(arch)}" and entry.get("exeName") == "Nova"
                and full.get("asset") == zip_desc["name"] and full.get("size") == zip_desc["size"]
                and full.get("sha256") == zip_desc["sha256"] and positive_int(full.get("exeSize"))
                and valid_hash(full.get("exeSha256")), f"manifest full ZIP mismatch: {arch}")
        deltas = entry.get("deltas")
        require(isinstance(deltas, list), f"invalid manifest delta list: {arch}")
        for patch in deltas:
            prior = patch.get("fromVersion")
            require(isinstance(prior, str) and re.fullmatch(r"\d+\.\d+\.\d+", prior) is not None,
                    "invalid delta source version")
            name = f"nova-{platform(arch)}-delta-{prior}-to-{version}.patch"
            require(patch.get("asset") == name and patch.get("toSha256") == full["exeSha256"]
                    and patch.get("toSize") == full["exeSize"] and valid_hash(patch.get("fromSha256"))
                    and name not in files, f"invalid or duplicate manifest delta: {name}")
            files[name] = check_desc({"name": name, "sha256": patch.get("sha256"), "size": patch.get("size")}, name)
    return files


def remote_descriptions(release):
    assets = release.get("assets")
    require(isinstance(assets, list), "release asset inventory unavailable")
    result = {}
    for asset in assets:
        name = asset.get("name")
        digest = asset.get("digest")
        require(isinstance(name, str) and Path(name).name == name and name not in result
                and asset.get("state") == "uploaded"
                and isinstance(digest, str) and digest.startswith("sha256:"),
                "remote asset missing unique uploaded SHA-256 identity")
        result[name] = check_desc({"name": name, "size": asset.get("size"), "sha256": digest[7:].lower()}, name)
    return result


def require_remote(expected, actual, *, exact=False):
    require(not exact or set(actual) == set(expected), "remote asset inventory differs from verified manifest")
    for name, desc in expected.items():
        require(actual.get(name) == desc, f"missing or mismatched remote asset: {name}")


def command(args, body=None):
    proc = subprocess.run(args, input=(json.dumps(body) if body is not None else None),
                          capture_output=True, text=True)
    if proc.returncode:
        # Never include command arguments (curl carries the runtime token).
        detail = proc.stderr.strip()[-600:]
        secret = os.environ.get("GH_TOKEN")
        if secret:
            detail = detail.replace(secret, "<redacted>")
        raise GateError(f"{args[0]} failed ({proc.returncode}): {detail}")
    return proc.stdout


class Github:
    def __init__(self, repo):
        require(re.fullmatch(r"[\w.-]+/[\w.-]+", repo) is not None, "invalid GitHub repository")
        self.repo = repo

    def api(self, method, path, body=None):
        args = ["gh", "api", "-X", method, f"repos/{self.repo}/{path}"]
        if body is not None:
            args.extend(["--input", "-"])
        return json.loads(command(args, body))

    def matches(self, tag):
        # Include drafts. In particular an old published release and an
        # abandoned duplicate draft must not cause a new POST.
        raw = command(["gh", "api", "--paginate", f"repos/{self.repo}/releases?per_page=100",
                       "--jq", f".[] | select(.tag_name == {json.dumps(tag)})"])
        result = []
        decoder = json.JSONDecoder()
        while raw.strip():
            raw = raw.lstrip()
            item, end = decoder.raw_decode(raw)
            require(isinstance(item, dict) and item.get("tag_name") == tag, "release lookup returned unexpected identity")
            result.append(item)
            raw = raw[end:]
        return result

    def get(self, release_id):
        return self.api("GET", f"releases/{release_id}")

    def tag_commit_optional(self, tag):
        # A successful, empty ls-remote is genuinely absent. Transport or
        # parsing failure is never absence, and an annotated tag is resolved
        # to its peeled commit, not to the tag object.
        raw_ref = f"refs/tags/{tag}"
        peeled = f"{raw_ref}^{{}}"
        refs = command(["git", "ls-remote", "--tags", "origin", raw_ref, peeled])
        found = {}
        for line in refs.splitlines():
            fields = line.split("\t")
            require(len(fields) == 2 and valid_sha(fields[0])
                    and fields[1] in (raw_ref, peeled) and fields[1] not in found,
                    f"malformed remote tag response: {tag}")
            found[fields[1]] = fields[0]
        if not found:
            return None
        require(raw_ref in found, f"missing tag ref for peeled result: {tag}")
        return found.get(peeled, found[raw_ref])

    def tag_commit(self, tag):
        commit = self.tag_commit_optional(tag)
        require(commit is not None, f"cannot establish immutable tag commit: {tag}")
        return commit

    def same_tree_source(self, tag, target_sha):
        require(command(["git", "rev-parse", "HEAD"]).strip() == target_sha, "publisher checkout commit mismatch")
        source = self.tag_commit(tag)
        command(["git", "fetch", "--depth=1", "origin", f"refs/tags/{tag}"])
        require(command(["git", "rev-parse", "FETCH_HEAD^{commit}"]).strip() == source,
                "develop tag changed during fetch")
        require(command(["git", "rev-parse", "FETCH_HEAD^{tree}"]).strip()
                == command(["git", "rev-parse", "HEAD^{tree}"]).strip(),
                "develop source code tree differs from the promoted release")
        return source

    def download(self, tag, desc, directory):
        name = desc["name"]
        command(["gh", "release", "download", tag, "--repo", self.repo,
                 "--pattern", name, "--dir", str(directory)])
        path = directory / name
        local_matches(path, desc)
        return path

    def create(self, tag, sha, channel, version):
        return self.api("POST", "releases", {
            "tag_name": tag, "target_commitish": sha, "draft": True,
            "prerelease": channel == "develop",
            "name": f"Nova macOS {'develop ' if channel == 'develop' else ''}v{version}",
        })

    def upload(self, release_id, path):
        token = os.environ.get("GH_TOKEN")
        require(bool(token), "GitHub Actions token unavailable")
        # No --clobber, delete, or automatic POST replay. On uncertain upload,
        # the same draft can be safely reconciled by checksum on a later run.
        command(["curl", "--fail-with-body", "-sS", "--connect-timeout", "20", "--max-time", "300",
                 "-X", "POST", "-H", f"Authorization: Bearer {token}",
                 "-H", "Accept: application/vnd.github+json", "-H", "X-GitHub-Api-Version: 2022-11-28",
                 "-H", "Content-Type: application/octet-stream", "--data-binary", f"@{path}",
                 f"https://uploads.github.com/repos/{self.repo}/releases/{release_id}/assets?name={path.name}"])

    def publish(self, release_id, channel, version, notes_body=None):
        body = {"draft": False, "prerelease": channel == "develop",
                "body": notes_body if notes_body is not None else
                f"macOS {channel + ' ' if channel == 'develop' else ''}v{version}"}
        if channel == "release":
            body["make_latest"] = "false"
        return self.api("PATCH", f"releases/{release_id}", body)


def locate(api, tag):
    matches = api.matches(tag)
    published = [r for r in matches if r.get("draft") is False]
    if published:
        require(len(published) == 1, "multiple published releases claim the same tag")
        return api.get(published[0]["id"])
    require(len(matches) <= 1, "multiple drafts claim this tag; no changes made")
    return api.get(matches[0]["id"]) if matches else None


def check_release_identity(release, tag, *, draft, sha=None):
    require(release.get("tag_name") == tag and release.get("draft") is draft
            and positive_int(release.get("id")), "unexpected release identity")
    if draft:
        require(release.get("target_commitish") == sha, "draft belongs to a different target commit")


def verify_published(api, release, tag, version, sha, channel):
    check_release_identity(release, tag, draft=False)
    require(api.tag_commit(tag) == sha, "published tag points to a different commit")
    actual = remote_descriptions(release)
    packages = {}
    for arch in ARCHES:
        packages[arch] = package_descriptions(
            version, arch, {kind: actual.get(name) for kind, name in package_names(version, arch).items()})
    require(MANIFEST in actual, "published update manifest missing")
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        manifest = read_json(api.download(tag, actual[MANIFEST], folder))
        require_remote(manifest_files(manifest, version, channel, packages), actual)
        receipt = None
        if RECEIPT in actual:
            receipt = read_json(api.download(tag, actual[RECEIPT], folder))
            require(receipt_packages(receipt, version, sha, channel) == packages,
                    "published receipts disagree with release assets")
    return packages, actual, receipt


def verify_tag_target(api, tag, sha):
    # GitHub ignores target_commitish when the tag already exists. Refuse a
    # mismatched *bare* tag as well as a mismatched published/draft release.
    # A failed read propagates instead of being interpreted as tag absence.
    commit = api.tag_commit_optional(tag)
    require(commit is None or commit == sha, f"existing tag points to a different commit: {tag}")


def preflight(api, version, sha, channel):
    identity(version, sha, channel)
    tag = tag_for(version, channel)
    verify_tag_target(api, tag, sha)
    release = locate(api, tag)
    if release is None:
        return True
    if release.get("draft") is True:
        check_release_identity(release, tag, draft=True, sha=sha)
        return True
    # Completed legacy releases can be verified by exact tag, real package
    # inventory and original manifest; missing build receipts are NOT
    # fabricated. A partial immutable release fails read-only.
    verify_published(api, release, tag, version, sha, channel)
    print(f"{tag} already published and complete; no uploads")
    return False


def promote(api, dev_tag, out, version, target_sha):
    identity(version, target_sha, "release")
    require(dev_tag == f"dev-v{version}", "promotion tag/version mismatch")
    source_sha = api.same_tree_source(dev_tag, target_sha)
    tag = tag_for(version, "develop")
    release = locate(api, tag)
    require(release is not None, "complete develop macOS release not available; retry after both architectures build")
    packages, actual, prior = verify_published(api, release, tag, version, source_sha, "develop")
    # No fake runId for a historical release without the new build receipts.
    source = {"kind": "legacy-promoted-release", "sha": source_sha, "channel": "develop",
              "tag": tag, "releaseId": release["id"]}
    if prior is not None:
        require(prior["source"]["kind"] == "build", "develop receipt must identify a native build")
        source.update(kind="promoted-release", runId=prior["source"]["runId"],
                      receiptSha256=actual[RECEIPT]["sha256"])
    out.mkdir(parents=True, exist_ok=False)
    for desc in flatten_packages(packages).values():
        api.download(tag, desc, out)
    for arch in ARCHES:
        check_zip(out / packages[arch]["zip"]["name"], arch)
    write_json(out / RECEIPT, combined_receipt(version, target_sha, "release", source, packages))


def local_publish_files(root, version, sha, channel):
    receipt_path = root / RECEIPT
    packages = receipt_packages(read_json(receipt_path), version, sha, channel)
    manifest_path = root / "deltas" / MANIFEST
    manifest = read_json(manifest_path)
    expected = manifest_files(manifest, version, channel, packages)
    paths = {name: (root / "deltas" / name if name.endswith(".patch") else root / name) for name in expected}
    for name, path in paths.items():
        local_matches(path, expected[name])
    for arch in ARCHES:
        check_zip(root / packages[arch]["zip"]["name"], arch,
                  full=manifest["platforms"][platform(arch)]["full"])
    expected[MANIFEST] = describe(manifest_path)
    expected[RECEIPT] = describe(receipt_path)
    paths.update({MANIFEST: manifest_path, RECEIPT: receipt_path})
    require({p.name for p in (root / "deltas").iterdir()} == {
        name for name in expected if name.endswith(".patch") or name == MANIFEST
    }, "unexpected file in generated delta inventory")
    return expected, paths


def publish(api, root, version, sha, channel):
    identity(version, sha, channel)
    tag = tag_for(version, channel)
    # Read-only early escape even on an explicit publisher rerun.
    if not preflight(api, version, sha, channel):
        return
    expected, paths = local_publish_files(root, version, sha, channel)
    release = locate(api, tag)
    if release is not None and release.get("draft") is False:
        verify_published(api, release, tag, version, sha, channel)
        return
    # A previous preflight is only a snapshot. Check again immediately
    # before creating a release or resuming any pre-existing draft.
    verify_tag_target(api, tag, sha)
    if release is None:
        release = api.create(tag, sha, channel, version)
    check_release_identity(release, tag, draft=True, sha=sha)
    release_id = release["id"]
    existing = remote_descriptions(release)
    # Prove ALL already uploaded assets before any write. No clobber on a
    # conflicting draft, and do not create a second draft on retry.
    require(set(existing).issubset(expected), "draft contains unrelated assets; no changes made")
    require_remote(existing, expected)
    # Creating a draft or fetching its inventory may span concurrent tag
    # creation; do not upload against a now mismatched destination.
    verify_tag_target(api, tag, sha)
    for name in sorted(expected):
        if name not in existing:
            api.upload(release_id, paths[name])
    final = api.get(release_id)
    check_release_identity(final, tag, draft=True, sha=sha)
    require_remote(expected, remote_descriptions(final), exact=True)
    # Last read-only fence before the irreversible publication request;
    # the post-publish check remains an independent verification.
    verify_tag_target(api, tag, sha)
    # The optional history was copied from the exact primary manifest and
    # is now already part of the checked manifest bytes. Never synthesize
    # a platform-specific history or let malformed optional notes stop a release.
    try:
        notes = manifest_notes(read_json(root / "deltas" / MANIFEST), channel, version, sha)
    except Exception:
        notes = None
    if notes is None:
        api.publish(release_id, channel, version)
    else:
        api.publish(release_id, channel, version, notes_body=render_body(notes))
    published = api.get(release_id)
    check_release_identity(published, tag, draft=False)
    require_remote(expected, remote_descriptions(published), exact=True)
    require(api.tag_commit(tag) == sha, "published tag commit does not match verified release")
    print(f"Published complete macOS release: {tag}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("stage-build", "collect", "preflight", "promote", "publish"))
    parser.add_argument("--version", required=True)
    parser.add_argument("--sha", required=True)
    parser.add_argument("--channel", choices=CHANNELS, required=True)
    parser.add_argument("--root", type=Path)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--arch", choices=ARCHES)
    parser.add_argument("--run-id")
    parser.add_argument("--repo")
    parser.add_argument("--dev-tag")
    a = parser.parse_args()
    try:
        if a.action == "stage-build":
            stage_build(a.root, a.out, a.version, a.sha, a.channel, a.run_id, a.arch)
        elif a.action == "collect":
            collect(a.root, a.out, a.version, a.sha, a.channel, a.run_id)
        else:
            api = Github(a.repo)
            if a.action == "preflight":
                needed = preflight(api, a.version, a.sha, a.channel)
                with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as f:
                    f.write(f"needs_publish={str(needed).lower()}\n")
            elif a.action == "promote":
                require(a.channel == "release", "promotion only applies to release channel")
                promote(api, a.dev_tag, a.out, a.version, a.sha)
            else:
                publish(api, a.root, a.version, a.sha, a.channel)
    except (GateError, OSError, ValueError, KeyError, TypeError, AttributeError, zipfile.BadZipFile) as exc:
        parser.exit(1, f"macOS release held: {exc}\n")


if __name__ == "__main__":
    main()
