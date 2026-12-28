#!/usr/bin/env python3
"""Pinned public-source architecture budget diagnostic, never merge."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess

HERE = Path(__file__).resolve().parent
NOVA_URL = "https://github.com/llyb120/nova-client.git"
LABELS = ("before", "planner")
PINS = {
    "before": ("f395e531f90ca2680d498bcc849d05b45938c325", "d6ae1944da68e2c13e5940544e5ea2e1b6c3d2da"),
    "planner": ("c45b70bca53a1f89f196261bf90b05c967668b2a", "cf977d30c4003bfaa045f17104b607734136f96d"),
}
FILES = ("mod", "runtime", "turn", "session", "config", "provider", "tools", "context",
         "history", "memory", "route", "bridge", "mcp", "local_provider", "codebuddy_provider")
PREFIX = "src-tauri/src/nova_tools_native/"
ENGINE = ("context.rs", "context/catalog.rs", "context/explore.rs", "context/explore/calls.rs",
          "context/explore/candidates.rs", "context/explore/compact.rs", "context/explore/shadow.rs", "context/go.rs")
ORIGINAL_TEST = "src-tauri/src/lyra/polaris_agent/retrieval_tests.rs"
TARGETS = ("run_turn_inner", "run_tools_with_speculative", "stream_chat", "execute_inner", "handle_prompt")
TASK = "分析 Lyra 整体架构、入口、调度、provider 和工具调用的主链路"
HARD_BYTES = 220 * 1024
FOCUS_BYTES = HARD_BYTES * 2 // 3


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def gitsha(data):
    return hashlib.sha1(b"blob " + str(len(data)).encode() + b"\0" + data).hexdigest()


def env_public():
    env = os.environ.copy()
    env.update(GIT_TERMINAL_PROMPT="0", GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
    for key in ("GH_TOKEN", "GITHUB_TOKEN", "GIT_ASKPASS", "SSH_ASKPASS", "CARGO_REGISTRY_TOKEN"):
        env.pop(key, None)
    return env


def run(args, cwd=None, env=None, **kwargs):
    return subprocess.run([str(a) for a in args], cwd=cwd, env=env or env_public(),
                          check=True, **kwargs)


def git(repo, *args, binary=False):
    result = run(["git", "-c", "credential.helper=", "-C", repo, *args],
                 stdout=subprocess.PIPE, timeout=180).stdout
    return result if binary else result.decode().strip()


def get_blob(repo, commit, item):
    path = item["path"]
    require(git(repo, "rev-parse", f"{commit}:{path}") == item["sha"], f"pin mismatch {path}")
    data = git(repo, "cat-file", "blob", item["sha"], binary=True)
    require((gitsha(data), sha(data), len(data)) == (item["sha"], item["sha256"], item["bytes"]),
            f"source bytes mismatch {path}")
    return data


def validate_pins(pins):
    require(set(pins) == set(LABELS), "exactly two corpus labels required")
    for label, (commit, tree) in PINS.items():
        row = pins[label]
        require((row["commit"], row["tree"]) == (commit, tree), "changed public pins")
        require([f["path"] for f in row["engine"]] == [PREFIX+p for p in ENGINE], "changed engine inventory")
        require([f["path"] for f in row["corpus"]] == [f"src-tauri/src/lyra/{p}.rs" for p in FILES],
                "changed actual regression corpus or order")
        require(row["originalTest"]["path"] == ORIGINAL_TEST, "changed original test source")
        require(tuple(g["symbol"] for g in row["gold"]) == TARGETS, "changed five function gold anchors")
        require(all(re.fullmatch(r"[0-9a-f]{40}", f["sha"]) and re.fullmatch(r"[0-9a-f]{64}", f["sha256"])
                    and f["bytes"] > 0 for f in row["engine"]+row["corpus"]+[row["originalTest"]]), "invalid source hashes")
        for g, file in zip(row["gold"], ("turn","turn","provider","tools","bridge")):
            require(g["file"] == f"src/lyra/{file}.rs" and 0 < g["start"] <= g["end"] and
                    re.fullmatch(r"[0-9a-f]{64}", g["sourceSha256"]), "bad body coordinates")
    require(pins["before"]["engine"] == pins["planner"]["engine"], "production engine bytes differ")
    require(pins["before"]["originalTest"] == pins["planner"]["originalTest"], "production original test differs")


def verify_sources(repo, pins):
    data = {}
    for label in LABELS:
        spec = pins[label]
        commit = spec["commit"]
        require(git(repo, "rev-parse", f"{commit}^{{tree}}") == spec["tree"], "actual source tree mismatch")
        data[label] = {f["path"]: get_blob(repo, commit, f) for f in spec["engine"]+spec["corpus"]+[spec["originalTest"]]}
        for g in spec["gold"]:
            rows = data[label]["src-tauri/"+g["file"]].decode().splitlines()
            expected = "\n".join(rows[g["start"]-1:g["end"]])
            require(sha(expected.encode()) == g["sourceSha256"], "real gold source mismatch")
            require(re.search(r"\bfn\s+"+g["symbol"]+r"(?:<|\()", rows[g["start"]-1]) and
                    rows[g["end"]-1].strip() == "}", "gold span is not the expected real body")
    return data


def fetch_public(root):
    root.mkdir()
    git(root, "init", "--bare", "-q")
    # One shallow transaction in an independent bare object store, no repeated
    # shallow-file updates in a corpus checkout.
    git(root, "-c", "maintenance.auto=false", "-c", "gc.auto=0", "fetch", "--quiet", "--no-tags",
        "--depth=1", NOVA_URL, *(f"{commit}:refs/diagnostic/{label}" for label,(commit,_) in PINS.items()))
    for label,(commit,tree) in PINS.items():
        require(git(root,"rev-parse",f"refs/diagnostic/{label}") == commit, "unexpected commit fetched")
        require(git(root,"rev-parse",f"refs/diagnostic/{label}^{{tree}}") == tree, "unexpected tree fetched")


def exact_original_test(data):
    original = data.decode()
    helper = re.search(r"(?ms)^fn whole\(file: &str\) -> Selection \{.*?^\}", original).group()
    test = re.search(r"(?ms)^#\[test\]\n(fn lyra_architecture_returns_implementations_from_whole_files_and_bulk_prefixes\(\) \{.*?^\})", original).group(1)
    require(TASK in test and "for prefixes in [false, true]" in test and
            "end: Some(250)" in test and "ws.assemble_focused(&selections, &[], &brief.evidence)" in test and
            all(f'"fn {n}' in test for n in TARGETS), "original target body mismatch")
    return (helper+"\n\n"+test+"\n").encode()


def replace_one(text, old, new):
    require(text.count(old) == 1, "trace insertion anchor missing or ambiguous: " + old[:90])
    return text.replace(old, new, 1)


def emit(kind, fields, indent):
    return indent + 'eprintln!("{}", serde_json::json!({"trace":"' + kind + '",' + fields + '}));\n'


def instrument_focus(text):
    a=text.index("    pub(super) fn focus_sources(")
    b=text.index("\n#[cfg(test)]",a)
    f=text[a:b]
    f=replace_one(f, "        for i in graph.order {\n",
        emit("focus_start",'"broad":broad,"coarse":&coarse,"files":&files,"graphCandidates":graph.order.len(),"budget":budget', "        ")+
        "        let mut trace_rank = 0usize;\n        for i in graph.order {\n            trace_rank += 1;\n")
    f=replace_one(f,"            let Some(&prefix) = coarse.get(&n.file) else {\n                continue;",
        "            let Some(&prefix) = coarse.get(&n.file) else {\n"+
        emit("focus_candidate",'"order":trace_rank,"file":&n.file,"symbol":&n.sym.name,"kind":&n.sym.kind,"start":n.sym.ln,"end":n.sym.end,"rank":n.rank(broad),"overlap":n.overlap,"weight":n.weight,"targets":n.targets.len(),"remaining":budget,"decision":"not-coarse"', "                ")+
        "                continue;")
    f=replace_one(f,"            let hit = n.anchor.is_some() || n.exact;\n",
        "            let hit = n.anchor.is_some() || n.exact;\n"+
        emit("focus_rank",'"order":trace_rank,"file":&n.file,"symbol":&sym.name,"kind":&sym.kind,"start":sym.ln,"end":sym.end,"rank":n.rank(broad),"overlap":n.overlap,"weight":n.weight,"targets":n.targets.len(),"anchor":n.anchor,"hit":hit,"prefix":prefix,"count":*count,"remaining":budget', "            "))
    f=replace_one(f,"            {\n                continue;\n            }\n            if !broad",
        "            {\n"+emit("focus_decision",'"order":trace_rank,"decision":"pre-filter","remaining":budget,"perFileLimit":*count >= 5,"insidePrefix":sym.end <= prefix && !hit,"unsupportedOrUnrelated":!hit && (!matches!(sym.kind.as_str(),"fn"|"method"|"const") || (n.overlap==0 && n.weight==0 && !sym.exp))', "                ")+
        "                continue;\n            }\n            if !broad")
    f=replace_one(f,"            if !broad && !hit && n.overlap == 0 && evidence.hits.iter().any(|h| h.file == n.file) {\n                continue;",
        "            if !broad && !hit && n.overlap == 0 && evidence.hits.iter().any(|h| h.file == n.file) {\n"+
        emit("focus_decision",'"order":trace_rank,"decision":"non-broad-unrelated","remaining":budget',"                ")+
        "                continue;")
    f=replace_one(f,"            let Ok(lines) = self.cached_lines(&n.file) else {\n                continue;",
        "            let Ok(lines) = self.cached_lines(&n.file) else {\n"+
        emit("focus_decision",'"order":trace_rank,"decision":"read-failed","remaining":budget',"                ")+
        "                continue;")
    f=replace_one(f,"            if size > budget || size > 64 * 1024 {\n                continue;",
        "            if size > budget || size > 64 * 1024 {\n"+
        emit("focus_decision",'"order":trace_rank,"decision":"size-rejected","size":size,"start":start,"end":sym.end,"remaining":budget,"budgetExceeded":size>budget,"singleBlockLimitExceeded":size>64*1024',"                ")+
        "                continue;")
    f=replace_one(f,"            budget -= size;\n",
        emit("focus_decision",'"order":trace_rank,"decision":"accepted","size":size,"start":start,"end":sym.end,"remaining":budget,"remainingAfter":budget-size',"            ")+
        "            budget -= size;\n")
    f=replace_one(f,"            ranges.insert(\n                0,",
        emit("focus_hit_window",'"file":&h.file,"line":h.ln,"start":h.ln.saturating_sub(5).max(1),"end":(h.ln+10).min(lines.len()),"remaining":budget',"            ")+
        "            ranges.insert(\n                0,")
    f=replace_one(f,"        ranges\n    }",
        emit("focus_end",'"remaining":budget,"ranges":&ranges',"        ")+"        ranges\n    }")
    return text[:a]+f+text[b:]


def instrument_assembly(text):
    a=text.index("    fn assemble_inner(")
    # Keep every existing condition and loop expression unchanged.
    b=text.index("        included_by_file.retain(",a)
    f=text[a:b]
    f=replace_one(f,"        let focused = evidence.map(|ev| self.focus_sources(ev, &file_order, &coarse)).unwrap_or_default();",
        emit("assemble_start",'"maxBytes":MAX_ASSEMBLED_BYTES,"maxAutoDepsBytes":MAX_AUTO_DEPS_BYTES,"bulk":bulk,"fileOrder":&file_order,"coarse":&coarse,"previews":&previews',"        ")+
        "        let focused = evidence.map(|ev| self.focus_sources(ev, &file_order, &coarse)).unwrap_or_default();")
    f=replace_one(f,"        for (blocks, dependency) in [(primary,false), (implementations,false), (focused,false), (helpers,true), (headers,false)] {\n",
        "        let mut trace_stage=0usize;\n        for (blocks, dependency) in [(primary,false), (implementations,false), (focused,false), (helpers,true), (headers,false)] {\n"+
        '            let trace_stage_name = ["primary","implementations","focused","helpers","headers"][trace_stage];\n            trace_stage+=1;\n'+
        emit("pack_stage",'"stage":trace_stage_name,"offered":&blocks,"usedBytes":used_bytes,"depBytesUsed":dep_bytes_used',"            "))
    f=replace_one(f,"                let Some(lines) = file_lines.get(&rel) else { continue };",
        '                let Some(lines) = file_lines.get(&rel) else {\n'+
        emit("pack_decision",'"stage":trace_stage_name,"file":&rel,"start":s,"end":e,"decision":"missing-source","usedBefore":used_bytes',"                    ")+
        '                    continue;\n                };')
    f=replace_one(f,"                if included.iter().any(|&(a,b)| a <= s && b >= e) { continue; }",
        '                if included.iter().any(|&(a,b)| a <= s && b >= e) {\n'+
        emit("pack_decision",'"stage":trace_stage_name,"file":&rel,"start":s,"end":e,"decision":"already-covered","usedBefore":used_bytes',"                    ")+
        '                    continue;\n                }')
    f=replace_one(f,"                if dependency && dep_bytes_used + bytes > MAX_AUTO_DEPS_BYTES { continue; }",
        '                if dependency && dep_bytes_used + bytes > MAX_AUTO_DEPS_BYTES {\n'+
        emit("pack_decision",'"stage":trace_stage_name,"file":&rel,"start":s,"end":e,"size":bytes,"decision":"dependency-budget","usedBefore":used_bytes,"depBytesUsed":dep_bytes_used',"                    ")+
        '                    continue;\n                }')
    f=replace_one(f,"                if used_bytes + bytes > MAX_ASSEMBLED_BYTES {\n",
        '                if used_bytes + bytes > MAX_ASSEMBLED_BYTES {\n'+
        emit("pack_decision",'"stage":trace_stage_name,"file":&rel,"start":s,"end":e,"size":bytes,"decision":"total-budget","usedBefore":used_bytes,"remaining":MAX_ASSEMBLED_BYTES-used_bytes',"                    "))
    f=replace_one(f,"                used_bytes += bytes;\n",
        emit("pack_decision",'"stage":trace_stage_name,"file":&rel,"start":s,"end":e,"size":bytes,"decision":"accepted","usedBefore":used_bytes,"usedAfter":used_bytes+bytes',"                ")+
        '                used_bytes += bytes;\n')
    f+=emit("pack_end",'"usedBytes":used_bytes,"depBytesUsed":dep_bytes_used,"omitted":&omitted',"        ")
    return text[:a]+f+text[b:]


def instrumented(data):
    return {PREFIX+"context/explore/candidates.rs":instrument_focus(data[PREFIX+"context/explore/candidates.rs"].decode()).encode(),
            PREFIX+"context/explore.rs":instrument_assembly(data[PREFIX+"context/explore.rs"].decode()).encode()}


def package_harness(root, data):
    root.mkdir()
    for name in ("Cargo.toml","Cargo.lock"):
        shutil.copyfile(HERE/name,root/name)
    lock=(root/"Cargo.lock").read_text()
    require(all(s=="registry+https://github.com/rust-lang/crates.io-index" for s in re.findall(r'^source = "([^"]+)"',lock,re.M)),
            "only locked public crates.io dependencies allowed")
    (root/"src").mkdir()
    shutil.copyfile(HERE/"harness.rs", root/"src/main.rs")
    (root/"src/original-test.rs").write_bytes(exact_original_test(data[ORIGINAL_TEST]))
    for path in ENGINE:
        out=root/"src"/path
        out.parent.mkdir(parents=True,exist_ok=True)
        out.write_bytes(data[PREFIX+path])


def build(root, out, env, label):
    with (out/f"build-{label}.log").open("wb") as log:
        run(["cargo","build","--locked","--release","-j","2"],cwd=root,env=env,stdout=log,stderr=subprocess.STDOUT,timeout=600)
    name="polaris-real-core-ab"+(".exe" if os.name=="nt" else "")
    dest=root.parent/(label+("-core.exe" if os.name=="nt" else "-core"))
    shutil.copyfile(root/"target/release"/name,dest)
    dest.chmod(0o700)
    return dest


def materialize_corpus(root, data, pin):
    source=root/"src/lyra"
    source.mkdir(exist_ok=True)
    for record in pin["corpus"]:
        path=record["path"]
        target=source/Path(path).name
        target.write_bytes(data[path])
        require(sha(target.read_bytes())==record["sha256"],"corpus copy mismatch")
    require(set(p.name for p in source.iterdir())=={f+".rs" for f in FILES},"unexpected source file in fixture")


def execute(exe, label, root, out, env, build_label, mode):
    # Identical isolated fixture path for exact and traced replays: the
    # focused packet contains absolute source headers. Independent HOME/cache
    # for each process ensures the comparison does not inherit warmed indexes.
    fixture_dir=root.parent/f"fixture-{label}-{mode}"
    fixture_dir.mkdir(exist_ok=True)
    require(not list(fixture_dir.iterdir()), "fixture from a prior process was not cleaned up")
    private=root.parent/f"private-{build_label}-{label}-{mode}"
    private.mkdir()
    isolated=env.copy()
    isolated.update(POLARIS_ARCHITECTURE_FIXTURE_TMP=str(fixture_dir),TMPDIR=str(private),
                    HOME=str(private),XDG_CACHE_HOME=str(private/"cache"),
                    NOVA_DATA_DIR=str(private/"nova-data"))
    for key in ("NOVA_CTX_DEBUG","NOVA_CONTEXT_GIT_HISTORY_DAYS","NOVA_TOOLS_PROFILE"):
        isolated.pop(key,None)
    with (out/f"{build_label}-{label}-{mode}.jsonl").open("wb") as results, \
         (out/f"{build_label}-{label}-{mode}.stderr.log").open("wb") as err:
        run([exe,HERE/"pins.json",label,mode],cwd=root,env=isolated,stdout=results,stderr=err,timeout=180)


def read_jsonl(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def summarize(out):
    summary={"scope":"actual production retrieval engine, pinned real regression corpus; original test body unchanged with isolated tempdir shim; no model calls","cases":[]}
    for label in LABELS:
        original=read_jsonl(out/f"exact-{label}-original-test.jsonl")
        require(len(original)==1 and original[0]["corpus"]==label,"missing original fixture result")
        a=read_jsonl(out/f"exact-{label}-trace-replay.jsonl")
        b=read_jsonl(out/f"traced-{label}-trace-replay.jsonl")
        require([r["prefixes"] for r in a]==[False,True]==[r["prefixes"] for r in b],"missing original selector variants")
        # Only timings may differ. Packet, actual selection, offered rows, and source
        # coverage must match exactly before the traced decisions are admissible.
        events=[]
        for line in (out/f"traced-{label}-trace-replay.stderr.log").read_text(encoding="utf-8").splitlines():
            if line.lstrip().startswith("{"):
                event=json.loads(line)
                require("trace" in event, "unexpected structured trace record")
                events.append(event)
        for plain,traced in zip(a,b):
            compare=lambda r:{k:v for k,v in r.items() if k not in ("openMs","briefingMs","assemblyMs")}
            equal=compare(plain)==compare(traced)
            prefixes=plain["prefixes"]
            start=next(i for i,r in enumerate(events) if r["trace"]=="case_start" and r["prefixes"]==prefixes)
            end=next(i for i,r in enumerate(events[start+1:],start+1) if r["trace"]=="case_end")
            scoped=events[start+1:end]
            ranked=[r for r in scoped if r["trace"]=="focus_rank"]
            decisions={r["order"]:r for r in scoped if r["trace"]=="focus_decision"}
            candidates=[dict(r, outcome=decisions.get(r["order"])) for r in ranked]
            key_rows=[r for r in candidates if r["symbol"] in TARGETS and r["file"] in
                      ("src/lyra/turn.rs","src/lyra/provider.rs","src/lyra/tools.rs","src/lyra/bridge.rs")]
            pack=[r for r in scoped if r["trace"]=="pack_decision"]
            coverage=plain["coverage"]
            actual_pass=all(r["present"] for r in coverage["originalSignatureAssertions"])
            require(all(r["outcome"] is not None for r in candidates) and
                    len([r for r in scoped if r["trace"]=="focus_start"])==1 and
                    len([r for r in scoped if r["trace"]=="pack_end"])==1,"incomplete native trace")
            def stages(kind):return [r for r in scoped if r["trace"]==kind]
            case={"corpus":label,"prefixes":prefixes,"originalFixture":original[0],
                "packetTraceExact":equal,"signaturesPass":actual_pass,"packetSha256":coverage["packetSha256"],
                "packetBytes":coverage["packetBytes"],"exactBodies":coverage["exactBodies"],
                "unresolvedHeaders":coverage["unresolvedHeaders"],"nonVerbatimCoordinates":coverage["nonVerbatimCoordinates"],
                "duplicateCoordinates":coverage["duplicateCoordinates"],"rankedCoarseCandidates":len(candidates),
                "allFocusCandidates":stages("focus_candidate")+candidates,
                "targetFocusCandidates":key_rows,"focusStart":stages("focus_start"),"focusEnd":stages("focus_end"),
                "focusHitWindows":stages("focus_hit_window"),"packStart":stages("assemble_start"),
                "packStages":stages("pack_stage"),"packDecisions":pack,"packEnd":stages("pack_end"),
                "untracedAssemblyMs":plain["assemblyMs"]}
            summary["cases"].append(case)
    (out/"summary.json").write_text(json.dumps(summary,indent=2,ensure_ascii=False)+"\n",encoding="utf-8")
    for case in summary["cases"]:
        headline={k:case[k] for k in ("corpus","prefixes","packetTraceExact","signaturesPass","packetBytes")}
        headline["bodies"]={r["symbol"]:f'{r["exactLines"]}/{r["requiredLines"]}' for r in case["exactBodies"]}
        print("ARCHITECTURE_RESULT "+json.dumps(headline),flush=True)
        for r in case["targetFocusCandidates"]:
            print("ARCHITECTURE_FOCUS "+json.dumps({"corpus":case["corpus"],"prefixes":case["prefixes"],"candidate":r}),flush=True)
        print("ARCHITECTURE_PACK_END "+json.dumps({"corpus":case["corpus"],"prefixes":case["prefixes"],"pack":case["packEnd"]}),flush=True)
    require(all(c["packetTraceExact"] and not c["unresolvedHeaders"] and not c["nonVerbatimCoordinates"] and
                not c["duplicateCoordinates"] for c in summary["cases"]), "HOLD: trace differs from actual packet or source rows not exact")
    before=[c for c in summary["cases"] if c["corpus"]=="before"]
    after=[c for c in summary["cases"] if c["corpus"]=="planner"]
    require(all(c["signaturesPass"] and c["originalFixture"]["originalFixturePassed"] for c in before),
            "HOLD: old true architecture control did not reproduce")
    require(not after[0]["signaturesPass"] and not after[0]["originalFixture"]["originalFixturePassed"] and
            any(r["symbol"]=="stream_chat" and not r["declarationIncluded"] for r in after[0]["exactBodies"]),
            "HOLD: exact old planner architecture regression did not reproduce")
    print("Diagnostic confirmed paired original target test and exact trace; no product change.",flush=True)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--validate-only",action="store_true")
    parser.add_argument("--local-object-store",type=Path)
    parser.add_argument("--work-root",type=Path)
    args=parser.parse_args()
    pins=json.loads((HERE/"pins.json").read_text(encoding="utf-8"))
    validate_pins(pins)
    if args.validate_only:
        if args.local_object_store:
            data=verify_sources(args.local_object_store.resolve(),pins)["before"]
            exact_original_test(data[ORIGINAL_TEST])
            instrumented(data)
        print("Verified immutable pin declaration; 8 identical engine modules, 15 real files per corpus, 5 full function spans.")
        return
    require(args.work_root and not args.local_object_store,"formal diagnostic uses an isolated public fetch")
    parent=args.work_root.resolve()
    parent.mkdir(parents=True,exist_ok=False)
    out=parent/"output"
    out.mkdir()
    repo=parent/"public-objects"
    fetch_public(repo)
    data=verify_sources(repo,pins)
    root=parent/"harness"
    package_harness(root,data["before"])
    shutil.copyfile(HERE/"pins.json",out/"pins.json")
    shutil.copyfile(root/"src/original-test.rs",out/"original-target-body-and-helper.rs")
    env=env_public()
    env.update(CARGO_HOME=str(parent/"cargo-home"),CARGO_REGISTRIES_CRATES_IO_PROTOCOL="sparse",CARGO_TERM_COLOR="never")
    exact=build(root,out,env,"exact")
    for label in LABELS:
        materialize_corpus(root,data[label],pins[label])
        execute(exact,label,root,out,env,"exact","original-test")
        execute(exact,label,root,out,env,"exact","trace-replay")
    changes=instrumented(data["before"])
    for path,content in changes.items():
        rel=path[len(PREFIX):]
        outpath=out/("instrumented-"+rel.replace("/","-"))
        outpath.write_bytes(content)
        (root/"src"/rel).write_bytes(content)
    traced=build(root,out,env,"traced")
    for label in LABELS:
        materialize_corpus(root,data[label],pins[label])
        execute(traced,label,root,out,env,"traced","trace-replay")
    summarize(out)


if __name__=="__main__":
    main()
