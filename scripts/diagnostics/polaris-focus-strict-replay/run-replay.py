#!/usr/bin/env python3
"""Read-only strict 158 replay on verified actual candidate source (never merge)."""
import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess

HERE=Path(__file__).resolve().parent
NOVA_URL="https://github.com/llyb120/nova-client.git"
VEGA_URL="https://github.com/llyb120/vega.git"
BASE="7583125d8aeba46e059cb0ab05bc2df5e1bd0a25"
BASE_TREE="8a034846f81d316fcf87fc958f5af2be43a333ca"
PRE="c40b78dde81a70788cf53e97a6ea96a480eb422f"
PRE_TREE="bd4d9e9dae165914e6e34b322387ee3fc27c1719"
CANDIDATE="278695371f14ae06a00dc79bb03209733ebe2cc8"
CANDIDATE_TREE="2353270718299ae68198f31ef367534c42c019ff"
ACTUAL_EXPLORER_BLOB="f2f8a0431e7df4786e8620fe779b0d46e7f56320"
ACTUAL_CANDIDATES_BLOB="7996bba7d721e917512bf893fab6a2988f40a3c4"
MERGED_EXPLORER_BLOB="d8a3d029beebf9662fac57c7c98d4e7f14a5029e"
MERGED_EXPLORER_SHA256="06c03118137e6c65d42e9d81d4a22ba8d12c00722559fadad5e593f7355f856f"
FIXTURE_SHA="959ee1972e348edaa3aac7f26b707243f17764920c3686fe0ed5cf800e3e6785"
EXPECTED_SHA="2916a96857dbd80275dcf6c1befced839fdf026e59017c6703da218a0fe15687"
BASE_PROVENANCE_SHA="499377f13c4c61f302c4ccdd66f5f9d529e1f32d8466dfb33429fab76a88928d"
PREFIX="src-tauri/src/nova_tools_native/"
EXPLORER=PREFIX+"context/explore.rs"
CANDIDATES=PREFIX+"context/explore/candidates.rs"
CHANGED={EXPLORER:ACTUAL_EXPLORER_BLOB,CANDIDATES:ACTUAL_CANDIDATES_BLOB}
SHA1=re.compile(r"^[0-9a-f]{40}$")

def require(ok,msg):
    if not ok:raise RuntimeError(msg)

def sha(b):return hashlib.sha256(b).hexdigest()

def gitsha(b):return hashlib.sha1(f"blob {len(b)}\0".encode()+b).hexdigest()

def env_public():
    e=os.environ.copy()
    e.update(GIT_TERMINAL_PROMPT="0",GIT_CONFIG_NOSYSTEM="1",GIT_CONFIG_GLOBAL=os.devnull)
    for key in ("GH_TOKEN","GITHUB_TOKEN","GIT_ASKPASS","SSH_ASKPASS","CARGO_REGISTRY_TOKEN"):
        e.pop(key,None)
    return e

def run(args,cwd=None,env=None,**kw):
    return subprocess.run([str(x) for x in args],cwd=cwd,env=env or env_public(),check=True,**kw)

def git(root,*args,binary=False):
    out=run(["git","-c","credential.helper=","-C",root,*args],stdout=subprocess.PIPE,timeout=180).stdout
    return out if binary else out.decode().strip()

def source(root,commit,path,expected=None):
    rel=PurePosixPath(path)
    require(not rel.is_absolute() and all(x not in (".","..","") for x in rel.parts) and "\\" not in path and ":" not in path,"source path scope")
    blob=git(root,"rev-parse",f"{commit}:{path}")
    require(SHA1.fullmatch(blob),"invalid public source object")
    b=git(root,"cat-file","blob",blob,binary=True)
    row={"path":path,"sha":blob,"bytes":len(b),"sha256":sha(b)}
    require(gitsha(b)==blob,"source byte mismatch")
    if expected:require(row=={k:expected[k] for k in row},"pinned source record differs")
    return b,row

def pinned_data():
    fixture_raw=(HERE/"real-repository-cases.json").read_bytes()
    old_raw=(HERE/"replay-engine-provenance.json").read_bytes()
    expected_raw=(HERE/"expected-after.json").read_bytes()
    require(sha(fixture_raw)==FIXTURE_SHA and sha(old_raw)==BASE_PROVENANCE_SHA and sha(expected_raw)==EXPECTED_SHA,
            "verified frozen inputs changed")
    f=json.loads(fixture_raw); p=json.loads(old_raw)
    require(p["baseline"]["commit"]==BASE and p["baselineTree"]==BASE_TREE and p["preSameOwner"]["commit"]==PRE and
            len(p["baseline"]["files"])==len(p["preSameOwner"]["files"])==8,
            "baseline source identity changed")
    require(f["engines"]["after"]==BASE and sum(len(c["gold"]) for g in f["corpora"] for c in g["cases"])==38,
            "real corpus fixture changed")
    return f,p

def fetch_engine_objects(root):
    require(all(SHA1.fullmatch(x) for x in (CANDIDATE,CANDIDATE_TREE,PRE,PRE_TREE,*CHANGED.values()))
            and len({CANDIDATE,BASE,PRE})==3,"candidate or pre-owner pin differs")
    root.mkdir()
    git(root,"init","--bare","-q")
    git(root,"-c","maintenance.auto=false","-c","gc.auto=0","fetch","--quiet","--no-tags","--depth=1",NOVA_URL,
        f"{BASE}:refs/diagnostic/baseline",f"{PRE}:refs/diagnostic/pre-owner",
        f"{CANDIDATE}:refs/diagnostic/candidate")
    for label,commit,tree in (("baseline",BASE,BASE_TREE),("pre-owner",PRE,PRE_TREE),("candidate",CANDIDATE,CANDIDATE_TREE)):
        require(git(root,"rev-parse",f"refs/diagnostic/{label}")==commit and
                git(root,"rev-parse",f"refs/diagnostic/{label}^{{tree}}")==tree,"public engine identity differs")

def checkout_corpus(root,url,spec):
    require(url in (NOVA_URL,VEGA_URL) and all(SHA1.fullmatch(spec[k]) for k in ("commit","tree")),"unexpected public corpus")
    root.mkdir()
    git(root,"init","-q")
    git(root,"-c","maintenance.auto=false","-c","gc.auto=0","fetch","--quiet","--no-tags","--depth=1",url,spec["commit"])
    require(git(root,"rev-parse","FETCH_HEAD")==spec["commit"],"fetched wrong corpus")
    git(root,"-c","advice.detachedHead=false","checkout","--quiet","--detach",spec["commit"])
    require(git(root,"rev-parse","HEAD^{tree}")==spec["tree"] and not git(root,"status","--porcelain"),"actual corpus not clean/exact")

def package_harness(root,objects,p):
    root.mkdir()
    for file in ("Cargo.toml","Cargo.lock"):
        shutil.copyfile(HERE/file,root/file)
    require(all(x=="registry+https://github.com/rust-lang/crates.io-index" for x in
                re.findall(r'^source = "([^"]+)"',(root/"Cargo.lock").read_text(),re.M)),
            "diagnostic Cargo dependencies must be public locked crates.io")
    old={r["path"]:r for r in p["baseline"]["files"]}
    pre={r["path"]:r for r in p["preSameOwner"]["files"]}
    require(set(old)==set(pre) and set(CHANGED)<=set(old),"unexpected context source inventory")
    require(git(objects,"rev-parse",f"{BASE}^{{tree}}")==BASE_TREE and
            git(objects,"rev-parse",f"{PRE}^{{tree}}")==PRE_TREE and
            git(objects,"rev-parse",f"{CANDIDATE}^{{tree}}")==CANDIDATE_TREE,
            "actual source tree differs")
    for commit in (BASE,PRE,CANDIDATE):
        source(objects,commit,p["wrapper"]["path"],p["wrapper"])
    actual={}; before_raw={}; official_raw={}; baseline_raw={}
    for path,record in old.items():
        baseline_raw[path],_=source(objects,BASE,path,record)
        before_raw[path],_=source(objects,PRE,path,pre[path])
        official_raw[path],actual[path]=source(objects,CANDIDATE,path)
    require(all(actual[path]["sha"]==expected for path,expected in CHANGED.items()),
            "actual published #160 two context blobs differ")
    # The official planner candidate was based on the pre-same-owner engine.
    # Every other context module must match that exact predecessor.
    require(all(actual[path]["sha"]==pre[path]["sha"] for path in old if path not in CHANGED),
            "unexpected additional official #160 retrieval source change")
    require(old[CANDIDATES]["sha"]==pre[CANDIDATES]["sha"],
            "representative helper already changed in the previous source baseline")
    # Exact 3-way merge, using only three verified public revisions. No
    # unrelated source changes are hidden by the explicit composition.
    merge_dir=root/"compose-source"
    merge_dir.mkdir()
    after_path=merge_dir/"same-owner.rs"
    pre_path=merge_dir/"pre-owner.rs"
    actual_path=merge_dir/"official160.rs"
    after_path.write_bytes(baseline_raw[EXPLORER])
    pre_path.write_bytes(before_raw[EXPLORER])
    actual_path.write_bytes(official_raw[EXPLORER])
    merged=run(["git","-c","credential.helper=","merge-file","-p",
                after_path,pre_path,actual_path],stdout=subprocess.PIPE,stderr=subprocess.PIPE,timeout=60).stdout
    require(gitsha(merged)==MERGED_EXPLORER_BLOB and sha(merged)==MERGED_EXPLORER_SHA256,
            "mechanical composition mismatch; do not test a different source")
    merged_record={"path":EXPLORER,"sha":gitsha(merged),"bytes":len(merged),"sha256":sha(merged)}
    provenance={"baselineCommit":BASE,"baselineTree":BASE_TREE,"preSameOwnerCommit":PRE,"preSameOwnerTree":PRE_TREE,
                "candidateOfficialCommit":CANDIDATE,"candidateOfficialTree":CANDIDATE_TREE,
                "candidateEngineScope":"explicit source composition: baseline #157 exact eight modules, apply only actual published #160 two context files; explorer exact three-way merge, candidates actual official blob. Not a deployed or merged Git commit.",
                "wrapper":p["wrapper"],"officialCandidateModules":list(actual.values()),
                "explorerMergeInputs":{"sameOwner":old[EXPLORER],"commonPreOwner":pre[EXPLORER],"actual160":actual[EXPLORER]},
                "mergedExplorer":merged_record,"builds":{}}
    for label in ("baseline","candidate"):
        dest=root/"src"/"bin"/label
        dest.mkdir(parents=True)
        shutil.copyfile(HERE/"harness.rs",dest/"main.rs")
        provenance["builds"][label]=[]
        for path,record in old.items():
            if label=="candidate" and path==CANDIDATES:
                data,row,commit=official_raw[path],actual[path],CANDIDATE
            elif label=="candidate" and path==EXPLORER:
                data,row,commit=merged,merged_record,"exact-3-way-composition"
            else:
                data,row,commit=baseline_raw[path],record,BASE
            out=dest/PurePosixPath(path[len(PREFIX):])
            out.parent.mkdir(parents=True,exist_ok=True)
            out.write_bytes(data)
            provenance["builds"][label].append(dict(row,sourceCommit=commit))
    return provenance


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--validate-only",action="store_true")
    parser.add_argument("--work-root",type=Path)
    args=parser.parse_args()
    f,p=pinned_data()
    if args.validate_only:
        print("Verified frozen #158 fixture, exact prior and published official #160 source pins, 112-packet after oracle.")
        return
    require(args.work_root,"isolated actual replay root required")
    parent=args.work_root.resolve()
    parent.mkdir(parents=True,exist_ok=False)
    out=parent/"output";out.mkdir()
    objects=parent/"engine-objects"
    fetch_engine_objects(objects)
    corpora={c["language"]:c for c in f["corpora"]}
    nova,vega=parent/"nova-corpus",parent/"vega-corpus"
    checkout_corpus(nova,NOVA_URL,corpora["Rust"])
    checkout_corpus(vega,VEGA_URL,corpora["TS"])
    harness=parent/"harness"
    prov=package_harness(harness,objects,p)
    (out/"engine-provenance.json").write_text(json.dumps(prov,indent=2)+"\n",encoding="utf-8")
    shutil.copyfile(HERE/"real-repository-cases.json",out/"ground-truth.json")
    shutil.copyfile(HERE/"expected-after.json",out/"expected-after.json")
    env=env_public()
    env.update(CARGO_HOME=str(parent/"cargo-home"),CARGO_REGISTRIES_CRATES_IO_PROTOCOL="sparse",CARGO_TERM_COLOR="never")
    with (out/"build.log").open("wb") as log:
        run(["cargo","build","--locked","--release","--bins","-j","2"],cwd=harness,env=env,
            stdout=log,stderr=subprocess.STDOUT,timeout=600)
    for lang,root,order in (("Rust",nova,("baseline","candidate")),("TS",vega,("candidate","baseline"))):
        for label in order:
            exe=harness/"target/release"/label
            with (out/f"{label}-{lang.lower()}.jsonl").open("wb") as result, (out/f"{label}-{lang.lower()}.stderr.log").open("wb") as err:
                run([exe,root,HERE/"real-repository-cases.json",lang,"2"],env=env,stdout=result,stderr=err,timeout=240)
            print(f"Actual native replay completed {label} {lang}",flush=True)
    run(["python3",HERE/"replay-check.py","--nova",nova,"--vega",vega,
         "--expected",HERE/"expected-after.json","--output",out],timeout=180)

if __name__=="__main__":
    main()
