#!/usr/bin/env python3
"""Run the isolated actual-source Polaris diagnostic. Never merge this branch."""
import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess

HERE = Path(__file__).resolve().parent
NOVA_URL = "https://github.com/llyb120/nova-client.git"
VEGA_URL = "https://github.com/llyb120/vega.git"
BEFORE = "c40b78dde81a70788cf53e97a6ea96a480eb422f"
AFTER = "7583125d8aeba46e059cb0ab05bc2df5e1bd0a25"
NOVA_CORPUS = "c83973c22ef08881cd01ed736426e21f7ed32801"
NOVA_CORPUS_TREE = "6d7ccb3fa81accbd052419e00a788ef6ef5edf4a"
VEGA = "a8e44d175bd15ebc704705c7f33763840d4d2e9b"
ENGINE_TREES = {
    BEFORE: "bd4d9e9dae165914e6e34b322387ee3fc27c1719",
    AFTER: "8a034846f81d316fcf87fc958f5af2be43a333ca",
}
FIXTURE_SHA = "959ee1972e348edaa3aac7f26b707243f17764920c3686fe0ed5cf800e3e6785"
WRAPPER_SHA = "c1d55060eba8812eb7a6df89cee9f0c3389ad446"
SOURCE_PREFIX = "src-tauri/src/nova_tools_native/"
SHA1 = re.compile(r"^[0-9a-f]{40}$")


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def sha256(b):
    return hashlib.sha256(b).hexdigest()


def git_blob_hash(b):
    return hashlib.sha1(b"blob " + str(len(b)).encode() + b"\0" + b).hexdigest()


def confined_relative(name):
    p = PurePosixPath(name)
    require(not p.is_absolute() and p.parts and
            all(x not in (".", "..", "") for x in p.parts) and
            "\\" not in name and ":" not in name, "unsafe relative source path")
    return p


def run(args, cwd=None, env=None, timeout=300, stdout=None, stderr=None):
    return subprocess.run([str(x) for x in args], cwd=cwd, env=env,
                          timeout=timeout, stdout=stdout, stderr=stderr, check=True)


def git(root, *args, binary=False):
    # Public Git only; do not inherit the checkout action's account config.
    # No parent/user repository is inspected.
    cmd = ["git", "-c", "credential.helper=", "-C", str(root), *args]
    response = run(cmd, env=public_env(), stdout=subprocess.PIPE, timeout=180)
    return response.stdout if binary else response.stdout.decode("utf-8").strip()


def public_env():
    env = os.environ.copy()
    env["GIT_TERMINAL_PROMPT"] = "0"
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    env["GIT_CONFIG_GLOBAL"] = os.devnull
    for key in ("GH_TOKEN", "GITHUB_TOKEN", "GIT_ASKPASS", "SSH_ASKPASS"):
        env.pop(key, None)
    return env


def checkout_public(root, url, commit, tree):
    require(url in (NOVA_URL, VEGA_URL), "unrecognized public corpus")
    require(SHA1.fullmatch(commit) and SHA1.fullmatch(tree), "unverified commit/tree")
    root.mkdir(parents=True, exist_ok=False)
    git(root, "init", "-q")
    git(root, "-c", "maintenance.auto=false", "-c", "gc.auto=0",
        "fetch", "--quiet", "--no-tags", "--depth=1", url, commit)
    require(git(root, "rev-parse", "FETCH_HEAD") == commit, "fetched unexpected public commit")
    git(root, "-c", "advice.detachedHead=false", "checkout", "--quiet", "--detach", commit)
    require(git(root, "rev-parse", "HEAD^{tree}") == tree, "unexpected corpus tree")
    require(not git(root, "status", "--porcelain"), "diagnostic requires a clean corpus")


def fetch_engine_objects(root):
    """Fetch both immutable engine pins in one dedicated shallow transaction.

    Keep the actual corpus checkout read-only after its first fetch. Using a
    separate bare object store with exactly one fetch avoids repeated shallow
    boundary updates and background automatic maintenance in the corpus repo.
    """
    require(BEFORE != AFTER and all(SHA1.fullmatch(c) for c in (BEFORE, AFTER)),
            "unverified engine pins")
    root.mkdir(parents=True, exist_ok=False)
    git(root, "init", "--bare", "-q")
    refs = {"before": BEFORE, "after": AFTER}
    git(root, "-c", "maintenance.auto=false", "-c", "gc.auto=0",
        "fetch", "--quiet", "--no-tags", "--depth=1", NOVA_URL,
        *(f"{commit}:refs/diagnostic/{key}" for key, commit in refs.items()))
    for key, commit in refs.items():
        ref = f"refs/diagnostic/{key}"
        require(git(root, "rev-parse", ref) == commit, "engine fetch mismatch")
        require(git(root, "rev-parse", f"{ref}^{{tree}}") == ENGINE_TREES[commit],
                "engine fetch tree mismatch")


def source_blob(root, commit, path, sha):
    confined_relative(path)
    require(SHA1.fullmatch(sha), "bad expected Git object")
    require(git(root, "rev-parse", f"{commit}:{path}") == sha, "pinned source blob mismatch")
    data = git(root, "cat-file", "blob", sha, binary=True)
    require(git_blob_hash(data) == sha, "pinned source byte mismatch")
    return data


def validate_fixture(fixture, provenance):
    require(fixture["engines"] == {"before": BEFORE, "after": AFTER}, "engine pins changed")
    corpus = {c["language"]: c for c in fixture["corpora"]}
    require(set(corpus) == {"Rust", "TS"}, "missing language corpus")
    require(corpus["Rust"]["commit"] == NOVA_CORPUS and corpus["Rust"]["tree"] == NOVA_CORPUS_TREE,
            "Nova corpus changed")
    require(corpus["TS"]["commit"] == VEGA and corpus["TS"]["tree"] == "9105d1033ac1a901331981f4e8a5d14f95633ef3",
            "Vega corpus changed")
    for lang, count in (("Rust", 20), ("TS", 18)):
        cases = corpus[lang]["cases"]
        require(len(cases) == 5 and len({c["id"] for c in cases}) == 5, "bad task count")
        require(sum(len(c["gold"]) for c in cases) == count, "bad source-span count")
        cap = next(c for c in cases if c["id"].endswith("-file-cap"))
        require(len(cap["gold"]) == 7 and len({g["file"] for g in cap["gold"]}) == 1,
                "missing real 7-name same-file control")
        for case in cases:
            for g in case["gold"]:
                confined_relative(g["file"])
                require(SHA1.fullmatch(g["blob"]), "bad fixture source SHA")
                require(g["end"] >= g["start"] > 0 and len(g["lines"]) == g["end"] - g["start"] + 1,
                        "gold coordinate mismatch")
                require(sha256("\n".join(g["lines"]).encode()) == g["sha256"], "gold text SHA mismatch")
                require(g["symbol"] in g["lines"][0], "gold declaration anchor mismatch")
    for key, commit, count in (("before", BEFORE, 8), ("after", AFTER, 8)):
        record = provenance[key]
        require(record["commit"] == commit and len(record["files"]) == count,
                "source version inventory mismatch")
        for f in record["files"]:
            require(f["path"].startswith(SOURCE_PREFIX) and SHA1.fullmatch(f["sha"]),
                    "non-context source in production module manifest")
            confined_relative(f["path"][len(SOURCE_PREFIX):])
    return corpus


def validate_real_corpus(root, corpus):
    require(git(root, "rev-parse", "HEAD") == corpus["commit"], "wrong test corpus commit")
    require(git(root, "rev-parse", "HEAD^{tree}") == corpus["tree"], "wrong test corpus tree")
    require(not git(root, "status", "--porcelain"), "dirty test corpus")
    for case in corpus["cases"]:
        for g in case["gold"]:
            data = source_blob(root, corpus["commit"], g["file"], g["blob"])
            lines = [line.rstrip("\r") for line in data.decode("utf-8").split("\n")]
            selected = lines[g["start"] - 1: g["end"]]
            require(selected == g["lines"], f"gold source mismatch {case['id']} {g['file']}")


def make_harness(root, engines, provenance):
    root.mkdir(parents=True, exist_ok=False)
    for f in ("Cargo.toml", "Cargo.lock"):
        shutil.copyfile(HERE / f, root / f)
    lock = (root / "Cargo.lock").read_text(encoding="utf-8")
    require(all(s == "registry+https://github.com/rust-lang/crates.io-index"
                for s in re.findall(r'^source = "([^"]+)"', lock, re.M)),
            "diagnostic dependencies must be public crates.io")
    for key, commit in (("before", BEFORE), ("after", AFTER)):
        require(git(engines, "rev-parse", f"{commit}^{{tree}}") == ENGINE_TREES[commit],
                "engine tree mismatch")
        # The related/preflight supplement replay and output budget are from
        # this exact wrapper; both engine commits have identical wrapper bytes.
        source_blob(engines, commit, "src-tauri/src/lyra/polaris_agent.rs", WRAPPER_SHA)
        dest = root / "src" / "bin" / key
        dest.mkdir(parents=True)
        shutil.copyfile(HERE / "harness.rs", dest / "main.rs")
        for f in provenance[key]["files"]:
            relative = confined_relative(f["path"][len(SOURCE_PREFIX):])
            out = dest.joinpath(*relative.parts)
            out.parent.mkdir(parents=True, exist_ok=True)
            data = source_blob(engines, commit, f["path"], f["sha"])
            require(len(data) == f["bytes"], "production source size mismatch")
            out.write_bytes(data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work-root", type=Path)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--validate-only", action="store_true")
    parser.add_argument("--local-nova", type=Path)
    parser.add_argument("--local-vega", type=Path)
    args = parser.parse_args()
    raw = (HERE / "real-repository-cases.json").read_bytes()
    require(sha256(raw) == FIXTURE_SHA, "frozen fixture bytes changed")
    fixture = json.loads(raw)
    provenance = json.loads((HERE / "source-provenance.json").read_text(encoding="utf-8"))
    corpus = validate_fixture(fixture, provenance)
    if args.validate_only:
        if args.local_nova and args.local_vega:
            validate_real_corpus(args.local_nova.resolve(), corpus["Rust"])
            validate_real_corpus(args.local_vega.resolve(), corpus["TS"])
        print("Verified fixture shape: 10 tasks, 38 exact spans, two 7-name controls.")
        return

    require(args.work_root and args.out, "isolated work-root and output required")
    require(not args.local_nova and not args.local_vega, "live diagnostic uses pinned public clones only")
    parent = args.work_root.resolve()
    parent.mkdir(parents=True, exist_ok=False)
    out = args.out.resolve()
    require(parent in out.parents, "diagnostic output must remain below isolated root")
    out.mkdir(parents=True, exist_ok=False)
    nova, vega = parent / "nova-corpus", parent / "vega-corpus"
    checkout_public(nova, NOVA_URL, NOVA_CORPUS, NOVA_CORPUS_TREE)
    checkout_public(vega, VEGA_URL, VEGA, corpus["TS"]["tree"])
    # The immutable engine store has its own single shallow fetch. Neither
    # corpus's .git/shallow, refs, or working tree is changed again.
    engines = parent / "engine-objects"
    fetch_engine_objects(engines)
    validate_real_corpus(nova, corpus["Rust"])
    validate_real_corpus(vega, corpus["TS"])
    harness = parent / "harness"
    make_harness(harness, engines, provenance)
    shutil.copyfile(HERE / "real-repository-cases.json", out / "ground-truth.json")
    shutil.copyfile(HERE / "source-provenance.json", out / "engine-source-provenance.json")
    env = public_env()
    env["CARGO_HOME"] = str(parent / "cargo-home")
    env["CARGO_REGISTRIES_CRATES_IO_PROTOCOL"] = "sparse"
    env["CARGO_TERM_COLOR"] = "never"
    # GitHub's standard public Rust dependencies only; no model,
    # app auth, provider key, or system-level dependency installation.
    with (out / "toolchain.log").open("wb") as log:
        run(["rustc", "--version"], env=env, stdout=log, stderr=subprocess.STDOUT)
        run(["cargo", "--version"], env=env, stdout=log, stderr=subprocess.STDOUT)
    with (out / "build.log").open("wb") as log:
        run(["cargo", "build", "--locked", "--release", "--bins", "-j", "2"], cwd=harness,
            env=env, stdout=log, stderr=subprocess.STDOUT, timeout=600)
    # Alternate pair order across the two corpus languages; separate
    # round 1 from warm/repeat round 2 in the result, not a provider benchmark.
    for lang, corpus_root, order in (
        ("Rust", nova, ("before", "after")),
        ("TS", vega, ("after", "before")),
    ):
        for engine in order:
            exe = harness / "target" / "release" / engine
            with (out / f"{engine}-{lang.lower()}.jsonl").open("wb") as result, \
                 (out / f"{engine}-{lang.lower()}.stderr.log").open("wb") as err:
                run([exe, corpus_root, HERE / "real-repository-cases.json", lang, "2"],
                    env=env, stdout=result, stderr=err, timeout=240)
            print(f"Actual native retrieval completed: {engine} {lang}", flush=True)
    run(["python3", HERE / "summarize.py", out], timeout=60)


if __name__ == "__main__":
    main()