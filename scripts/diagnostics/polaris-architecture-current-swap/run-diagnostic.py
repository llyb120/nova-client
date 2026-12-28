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
    "before": ("278695371f14ae06a00dc79bb03209733ebe2cc8", "2353270718299ae68198f31ef367534c42c019ff"),
    "planner": ("99f2d2342756c7cfb48177760ce471244c8de6df", "b3c5d39229e985a528b4fdfcd1642aa6fab26e90"),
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
    require([a["path"] for a,b in zip(pins["before"]["engine"],pins["planner"]["engine"]) if a!=b]
            == [PREFIX+"context/explore.rs",PREFIX+"context/explore/shadow.rs"],
            "unexpected official context changes")
    require([a["path"] for a,b in zip(pins["before"]["corpus"],pins["planner"]["corpus"]) if a!=b]
            == ["src-tauri/src/lyra/turn.rs"], "unexpected real corpus changes")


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
    require(exact_original_test(data["before"][ORIGINAL_TEST]) == exact_original_test(data["planner"][ORIGINAL_TEST]),
            "original architecture function/helper changed")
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
        emit("focus_start",'"broad":broad,"coarse":&coarse,"files":&files,"graphCandidates":graph.order.len(),"budget":budget,"named":&named,"mentioned":&mentioned,"direct":&direct', "        ")+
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
    f=replace_one(f,"            if size > budget || size > 64 * 1024 {\n",
        "            if size > budget || size > 64 * 1024 {\n"+
        emit("focus_decision",'"order":trace_rank,"decision":"size-rejected","size":size,"start":start,"end":sym.end,"remaining":budget,"budgetExceeded":size>budget,"singleBlockLimitExceeded":size>64*1024,"firstNamed":first_named,"implementation":implementation',"                "))
    f=replace_one(f,"            budget -= size;\n",
        emit("focus_decision",'"order":trace_rank,"decision":"accepted","size":size,"start":start,"end":sym.end,"remaining":budget,"remainingAfter":budget-size',"            ")+
        "            budget -= size;\n")
    f=replace_one(f,"            ranges.insert(\n                0,",
        emit("focus_hit_window",'"file":&h.file,"line":h.ln,"start":h.ln.saturating_sub(5).max(1),"end":(h.ln+10).min(lines.len()),"remaining":budget',"            ")+
        "            ranges.insert(\n                0,")
    f=replace_one(f,"        (ranges, swap)\n    }",
        emit("focus_end",'"remaining":budget,"ranges":&ranges,"acceptedImplementations":accepted.iter().map(|v| serde_json::json!({"range":&v.range,"tier":v.tier,"bytes":v.bytes})).collect::<Vec<_>>(),"rejectedNamed":rejected.iter().map(|v| serde_json::json!({"range":&v.range,"tier":v.tier,"bytes":v.bytes})).collect::<Vec<_>>(),"proposedSwap":swap.as_ref().map(|v| serde_json::json!({"victim":&v.victim,"replacement":&v.replacement,"victimBytes":v.victim_bytes,"replacementBytes":v.replacement_bytes}))',"        ")+"        (ranges, swap)\n    }")
    text=text[:a]+f+text[b:]
    # Record the actual original choose function's decision inputs, before
    # its unchanged short-circuit guard and same-tier payer search.
    a=text.index("fn choose_focus_swap(")
    b=text.index("pub(super) fn overview",a)
    f=text[a:b]
    f=replace_one(f,"    for target in rejected {\n",
        "    for target in rejected {\n"+
        emit("swap_choice_input",'"target":&target.range,"targetTier":target.tier,"targetBytes":target.bytes,"directTarget":direct.contains(&target.range.0),"sameFileAccepted":accepted.iter().filter(|v| v.range.0==target.range.0).map(|v| serde_json::json!({"range":&v.range,"tier":v.tier,"bytes":v.bytes})).collect::<Vec<_>>(),"eligiblePayers":accepted.iter().rev().filter(|v| v.tier==target.tier && v.bytes>=target.bytes && v.range.0!=target.range.0 && !mentioned.contains(&v.range.0) && !direct.contains(&v.range.0)).map(|v| serde_json::json!({"range":&v.range,"tier":v.tier,"bytes":v.bytes})).collect::<Vec<_>>()',"        "))
    f=replace_one(f,"        if direct.contains(&target.range.0) || accepted.iter().any(|a| a.range.0 == target.range.0) {\n            continue;",
        "        if direct.contains(&target.range.0) || accepted.iter().any(|a| a.range.0 == target.range.0) {\n"+
        emit("swap_choice_rejected",'"target":&target.range,"directTarget":direct.contains(&target.range.0),"sameFileAlreadyAccepted":accepted.iter().any(|a| a.range.0 == target.range.0)',"            ")+"            continue;")
    f=replace_one(f,"        return Some(FocusSwap {",
        emit("swap_choice_selected",'"target":&target.range,"victim":&victim.range,"targetBytes":target.bytes,"victimBytes":victim.bytes',"        ")+"        return Some(FocusSwap {")
    return text[:a]+f+text[b:]


def instrument_assembly(text):
    a=text.index("    fn assemble_inner(")
    # Keep every existing condition and loop expression unchanged.
    b=text.index("        included_by_file.retain(",a)
    f=text[a:b]
    f=replace_one(f,"        let (focused, focus_swap) = evidence.map(|ev| self.focus_sources(ev, &file_order, &coarse)).unwrap_or_default();",
        emit("assemble_start",'"maxBytes":MAX_ASSEMBLED_BYTES,"maxAutoDepsBytes":MAX_AUTO_DEPS_BYTES,"bulk":bulk,"fileOrder":&file_order,"coarse":&coarse,"previews":&previews',"        ")+
        "        let (focused, focus_swap) = evidence.map(|ev| self.focus_sources(ev, &file_order, &coarse)).unwrap_or_default();")
    f=replace_one(f,"        let focus_swap = focus_swap.filter(|swap| swap.preserves_headers(&headers)\n",
        emit("pack_swap_offer",'"offer":focus_swap.as_ref().map(|swap| serde_json::json!({"victim":&swap.victim,"replacement":&swap.replacement,"preservesHeaders":swap.preserves_headers(&headers),"hasOfferedExplicitOrDependency":primary.iter().chain(&implementations).chain(&helpers).any(|(file,_,_)| file==&swap.victim.0)}))',"        ")+
        "        let focus_swap = focus_swap.filter(|swap| swap.preserves_headers(&headers)\n")
    f=replace_one(f,"        for (stage, (blocks, dependency)) in [(primary,false), (implementations,false), (focused,false), (helpers,true), (headers,false)].into_iter().enumerate() {\n",
        "        for (stage, (blocks, dependency)) in [(primary,false), (implementations,false), (focused,false), (helpers,true), (headers,false)].into_iter().enumerate() {\n"+
        '            let trace_stage_name = ["primary","implementations","focused","helpers","headers"][stage];\n'+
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
    f=replace_one(f,"        if let Some(swap) = focus_swap {\n            swap.apply(&mut included_by_file, &mut omitted, &mut used_bytes, &file_lines,\n                victim_admitted_as_focus);\n        }",
        "        if let Some(swap) = focus_swap {\n"+
        emit("pack_swap_apply",'"victim":&swap.victim,"replacement":&swap.replacement,"victimAdmitted":victim_admitted_as_focus,"included":&included_by_file,"omitted":&omitted,"usedBefore":used_bytes',"            ")+
        "            let applied=swap.apply(&mut included_by_file, &mut omitted, &mut used_bytes, &file_lines,\n                victim_admitted_as_focus);\n"+
        emit("pack_swap_result",'"applied":applied,"usedAfter":used_bytes',"            ")+"        }")
    f+=emit("pack_end",'"usedBytes":used_bytes,"depBytesUsed":dep_bytes_used,"omitted":&omitted,"included":&included_by_file',"        ")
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


def exact_current_failure(original, signatures):
    # The catch_unwind result is the actual original assertion message.
    # Bind it to the first line, not a later mention in packet/source text.
    # A standard GitHub UTC log timestamp may prefix that same line.
    panic=original.get("originalFixturePanic")
    if original.get("originalFixturePassed") is not False or not isinstance(panic,str):
        return False
    lines=panic.splitlines()
    if not lines:
        return False
    head=re.sub(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z\s+", "", lines[0])
    if head!="prefixes=true missing fn stream_chat(":
        return False
    # Original asserts these five needles in this order. The first two must
    # have succeeded, and the exact third needle must be absent in replay.
    expected=["fn run_turn_inner","fn run_tools_with_speculative","fn stream_chat(",
              "fn execute_inner","fn handle_prompt("]
    if [r["needle"] for r in signatures]!=expected:
        return False
    present={r["needle"]:r["present"] for r in signatures}
    return (present["fn run_turn_inner"] is True and present["fn run_tools_with_speculative"] is True
            and present["fn stream_chat("] is False)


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
                "signatureAssertions":coverage["originalSignatureAssertions"],
                "unresolvedHeaders":coverage["unresolvedHeaders"],"nonVerbatimCoordinates":coverage["nonVerbatimCoordinates"],
                "duplicateCoordinates":coverage["duplicateCoordinates"],"rankedCoarseCandidates":len(candidates),
                "allFocusCandidates":stages("focus_candidate")+candidates,
                "targetFocusCandidates":key_rows,"focusStart":stages("focus_start"),"focusEnd":stages("focus_end"),
                "focusHitWindows":stages("focus_hit_window"),"packStart":stages("assemble_start"),
                "packStages":stages("pack_stage"),"packDecisions":pack,"packEnd":stages("pack_end"),
                "swapChoiceInput":stages("swap_choice_input"),"swapChoiceRejected":stages("swap_choice_rejected"),
                "swapChoiceSelected":stages("swap_choice_selected"),"packSwapOffer":stages("pack_swap_offer"),
                "packSwapApply":stages("pack_swap_apply"),"packSwapResult":stages("pack_swap_result"),
                "untracedAssemblyMs":plain["assemblyMs"]}
            summary["cases"].append(case)
    (out/"summary.json").write_text(json.dumps(summary,indent=2,ensure_ascii=False)+"\n",encoding="utf-8")
    for case in summary["cases"]:
        headline={k:case[k] for k in ("corpus","prefixes","packetTraceExact","signaturesPass","packetBytes")}
        headline["bodies"]={r["symbol"]:f'{r["exactLines"]}/{r["requiredLines"]}' for r in case["exactBodies"]}
        print("ARCHITECTURE_RESULT "+json.dumps(headline),flush=True)
        for r in case["targetFocusCandidates"]:
            print("ARCHITECTURE_FOCUS "+json.dumps({"corpus":case["corpus"],"prefixes":case["prefixes"],"candidate":r}),flush=True)
        print("ARCHITECTURE_SWAP "+json.dumps({"corpus":case["corpus"],"prefixes":case["prefixes"],
              **{k:case[k] for k in ("swapChoiceInput","swapChoiceRejected","swapChoiceSelected","packSwapOffer","packSwapResult")}}),flush=True)
        print("ARCHITECTURE_PACK_END "+json.dumps({"corpus":case["corpus"],"prefixes":case["prefixes"],"usedBytes":case["packEnd"][0]["usedBytes"]}),flush=True)
    require(all(c["packetTraceExact"] and not c["unresolvedHeaders"] and not c["nonVerbatimCoordinates"] and
                not c["duplicateCoordinates"] for c in summary["cases"]), "HOLD: trace differs from actual packet or source rows not exact")
    before=[c for c in summary["cases"] if c["corpus"]=="before"]
    after=[c for c in summary["cases"] if c["corpus"]=="planner"]
    require(all(c["signaturesPass"] and c["originalFixture"]["originalFixturePassed"] for c in before),
            "HOLD: old true architecture control did not reproduce")
    require(after[0]["signaturesPass"] and not after[1]["signaturesPass"] and
            exact_current_failure(after[1]["originalFixture"], after[1]["signatureAssertions"]) and
            any(r["symbol"]=="stream_chat" and not r["declarationIncluded"] for r in after[1]["exactBodies"]),
            "HOLD: exact current prefix-only stream_chat original assertion did not reproduce")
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
            data=verify_sources(args.local_object_store.resolve(),pins)["planner"]
            exact_original_test(data[ORIGINAL_TEST])
            instrumented(data)
        print("Verified immutable public pins; same current eight engine modules used for both real corpora, five full function spans, current original fixture.")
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
    package_harness(root,data["planner"])
    shutil.copyfile(HERE/"pins.json",out/"pins.json")
    shutil.copyfile(root/"src/original-test.rs",out/"original-target-body-and-helper.rs")
    env=env_public()
    env.update(CARGO_HOME=str(parent/"cargo-home"),CARGO_REGISTRIES_CRATES_IO_PROTOCOL="sparse",CARGO_TERM_COLOR="never")
    exact=build(root,out,env,"exact")
    for label in LABELS:
        materialize_corpus(root,data[label],pins[label])
        execute(exact,label,root,out,env,"exact","original-test")
        execute(exact,label,root,out,env,"exact","trace-replay")
    changes=instrumented(data["planner"])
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
