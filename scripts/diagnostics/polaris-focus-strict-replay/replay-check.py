#!/usr/bin/env python3
"""Exact #158 after-engine non-regression gate, for a future pinned candidate.

The prior official artifact is used once to freeze exact source and packet
oracles. The formal replay reads only two public pinned corpora and two
actual native instrument-free output sets. It must not fetch prior artifacts
or use credentials inside CI. Timing is recorded but never a quality gate.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import zipfile

HERE = Path(__file__).resolve().parent
ARTIFACT_SHA = "d20d9d0edab0ecc28c065c8a3699eca7a6d7f804ee070580224a1a8ab80f8b8a"
FIXTURE_SHA = "959ee1972e348edaa3aac7f26b707243f17764920c3686fe0ed5cf800e3e6785"
BASE_ENGINE = "7583125d8aeba46e059cb0ab05bc2df5e1bd0a25"
OLD_RUNTIME_ROOT = {
    "Rust": "/home/runner/work/_temp/polaris-owner-confirm-52311062576-1/nova-corpus",
    "TS": "/home/runner/work/_temp/polaris-owner-confirm-52311062576-1/vega-corpus",
}
LANGS = ("Rust", "TS")
CORPORA = {
    "Rust": ("c83973c22ef08881cd01ed736426e21f7ed32801", "6d7ccb3fa81accbd052419e00a788ef6ef5edf4a"),
    "TS": ("a8e44d175bd15ebc704705c7f33763840d4d2e9b", "9105d1033ac1a901331981f4e8a5d14f95633ef3"),
}
CASE_IDS = {
    "Rust": ("rust-exact", "rust-multi", "rust-import", "rust-six-locations", "rust-file-cap"),
    "TS": ("ts-exact", "ts-multi", "ts-import", "ts-wait-idle", "ts-file-cap"),
}


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def sha(b):
    return hashlib.sha256(b).hexdigest()


def digest(value):
    return sha(json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",",":")).encode())


def git(root, *args):
    env=os.environ.copy()
    env.update(GIT_TERMINAL_PROMPT="0", GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
    for key in ("GH_TOKEN", "GITHUB_TOKEN", "GIT_ASKPASS", "SSH_ASKPASS"):
        env.pop(key,None)
    return subprocess.check_output(["git","-c","credential.helper=","-C",str(root),*args],env=env,timeout=60)


def git_text(root,*args):
    return git(root,*args).decode().strip()


def safe_rel(path):
    p=PurePosixPath(path)
    return (not p.is_absolute() and p.parts and all(x not in ("",".","..") for x in p.parts)
            and "\\" not in path and ":" not in path)


def source_lines(data):
    rows=data.decode("utf-8").split("\n")
    if rows and rows[-1]=="":
        rows.pop()
    return [r[:-1] if r.endswith("\r") else r for r in rows]


class Corpus:
    def __init__(self, root, language, permitted):
        self.root=root.resolve()
        self.language=language
        self.commit,tree=CORPORA[language]
        require(git_text(self.root,"rev-parse","HEAD")==self.commit and
                git_text(self.root,"rev-parse","HEAD^{tree}")==tree and
                not git_text(self.root,"status","--porcelain"),"fixed clean public corpus required")
        self.permitted=permitted
        self.sources={}
        self.provenance={}

    def lines(self,file):
        require(safe_rel(file) and file in self.permitted,f"unexpected packet source {file}")
        if file not in self.sources:
            blob=git_text(self.root,"rev-parse",f"{self.commit}:{file}")
            raw=git(self.root,"cat-file","blob",blob)
            require(hashlib.sha1(f"blob {len(raw)}\0".encode()+raw).hexdigest()==blob,"pinned source byte mismatch")
            self.provenance[file]={"blob":blob,"bytes":len(raw),"sha256":sha(raw)}
            self.sources[file]=source_lines(raw)
        return self.sources[file]


def read_rows(data):
    return [json.loads(l) for l in data.decode("utf-8").splitlines() if l.strip()]


def load_fixture():
    raw=(HERE/"real-repository-cases.json").read_bytes()
    require(sha(raw)==FIXTURE_SHA,"original #158 fixture changed")
    f=json.loads(raw)
    require(f["engines"]["after"]==BASE_ENGINE,"original after-engine pin changed")
    require(f["compactBudgetBytes"]>0,"missing actual compact budget")
    for c in f["corpora"]:
        require((c["commit"],c["tree"])==CORPORA[c["language"]],"corpus pin differs")
        require(tuple(task["id"] for task in c["cases"])==CASE_IDS[c["language"]],"fixed case inventory changed")
    require(sum(len(case["gold"]) for c in f["corpora"] for case in c["cases"])==38,"38 actual source spans required")
    return f


def key_of(row):
    m=row["measurement"]
    return row["language"],m["case"],m["round"]


def packet_key(p):
    return p["variant"],p["control"],p["mode"]


def expected_case(f,language,case_id):
    return next(case for c in f["corpora"] if c["language"]==language for case in c["cases"] if case["id"]==case_id)


def coords_and_normalized(packet, corpus, runtime_root):
    # Independently verify every emitted source row against its actual pinned
    # public Git blob. Only the first header's fixture root and actual absolute
    # source section headers may vary across runner paths; source body and
    # every other character in the packet remain part of the exact digest.
    r=packet["result"]
    require("error" not in r and r["unresolvedHeaders"]==[] and
            r["duplicateCoordinates"]==r["nonVerbatimRowsOrTruncation"]==0,"native source quality failure")
    text=r["packet"]
    require(sha(text.encode())==r["packetSha256"] and len(text.encode())==r["bytes"],"native packet bytes mismatch")
    first,*rest=text.split("\n")
    require(first.endswith(runtime_root) and first.count(runtime_root)==1,"actual fixture root mismatch")
    first=first[:-len(runtime_root)]+"<CORPUS_ROOT>"
    normalized=[first]
    found={}
    active=None
    headers=[]
    files=set()
    for line in rest:
        match=re.fullmatch(r"## (.+):([0-9]+)-([0-9]+)",line)
        if match:
            path,start,end=match.groups()
            start,end=int(start),int(end)
            if path.startswith(runtime_root+"/"):
                rel=path[len(runtime_root)+1:]
                normalized.append(f"## <CORPUS_ROOT>/{rel}:{start}-{end}")
            else:
                rel=path
                normalized.append(line)
            require(rel in r["actualPacketFiles"] and safe_rel(rel),"unresolved or foreign source header")
            src=corpus.lines(rel)
            require(0<start<=end<=len(src),"section source range outside real file")
            files.add(rel)
            headers.append((rel,start,end))
            active=(rel,start,end,src,start)
            continue
        require(runtime_root not in line,"unexpected runner location in source or metadata")
        normalized.append(line)
        if active is None:
            continue
        rel,first_row,last_row,src,next_row=active
        if packet["mode"]=="focused":
            if next_row>last_row:
                active=None
                continue
            coordinate=next_row
            original=line
            active=(rel,first_row,last_row,src,next_row+1)
        else:
            number,sep,original=line.partition("|")
            if not sep or not re.fullmatch(r"[0-9]+",number):
                continue
            coordinate=int(number)
            if not first_row<=coordinate<=last_row:
                # Non-source footer or another heading cannot masquerade as a source row.
                raise RuntimeError("numbered compact row outside section")
        require((rel,coordinate) not in found,"duplicate exact source coordinate")
        require(src[coordinate-1]==original,f"non-verbatim real source {rel}:{coordinate}")
        found[rel,coordinate]=original
    require(files==set(r["actualPacketFiles"]),"native source-file inventory mismatch")
    # Preserve per-section boundaries alongside coordinate identities.
    return found,"\n".join(normalized),headers


def case_signature(row, f, corpus, runtime_root):
    language,case_id,round_number=key_of(row)
    m=row["measurement"]
    require(language==corpus.language and row["corpusCommit"]==corpus.commit and
            row["compactBudgetBytes"]==f["compactBudgetBytes"] and
            m["realModelRequests"]==0 and round_number in (1,2),"native row identity/budget changed")
    case=expected_case(f,language,case_id)
    gold={}
    for g in case["gold"]:
        source=corpus.lines(g["file"])[g["start"]-1:g["end"]]
        require(source==g["lines"] and sha("\n".join(source).encode())==g["sha256"] and
                corpus.provenance[g["file"]]["blob"]==g["blob"],"real gold source mismatch")
        gold.update({(g["file"],g["start"]+i):line for i,line in enumerate(source)})
    discover={k:v for k,v in m.items() if k not in ("openMs","briefingMs","packets")}
    require(runtime_root not in json.dumps(discover,ensure_ascii=False),"runner-specific discovery field")
    packets={}
    for p in m["packets"]:
        pk=packet_key(p)
        require(pk not in packets and pk[2] in ("compact","focused"),"duplicate or invalid packet variant")
        r=p["result"]
        found,normalized,headers=coords_and_normalized(p,corpus,runtime_root)
        require(len(r["perSpan"])==len(case["gold"]),"native gold inventory differs")
        missing_spans=0
        for g,n in zip(case["gold"],r["perSpan"]):
            missing=[i for i in range(g["start"],g["end"]+1) if (g["file"],i) not in found]
            require((n["file"],n["symbol"],n["start"])==(g["file"],g["symbol"],g["start"]) and
                    n["required"]==len(g["lines"]) and n["exact"]==len(g["lines"])-len(missing) and
                    n["missingSourceLines"]==missing,"native coverage disagrees with exact source coordinates")
            missing_spans+=bool(missing)
        require(missing_spans==r["missingSpans"] and len(set(found)-set(gold))==r["nonGoldSourceCoordinates"],
                "native coordinate totals differ")
        meta={k:v for k,v in r.items() if k not in ("bytes","packetSha256","packet")}
        sig={"key":list(pk),"selectionSHA256":digest(p["selection"]),
             "normalizedPacketSHA256":sha(normalized.encode()),"normalizedPacketBytes":len(normalized.encode()),
             "coordinateSHA256":digest([[file,n,found[file,n]] for file,n in sorted(found)]),
             "sourceRows":len(found),"headerSHA256":digest(headers),"headerCount":len(headers),
             "metadataSHA256":digest(meta),"perSpan":r["perSpan"],"nonGoldSourceCoordinates":r["nonGoldSourceCoordinates"]}
        packets[pk]=sig
    return {"key":[language,case_id,round_number],"discoverySHA256":digest(discover),
            "packets":[packets[k] for k in sorted(packets)]}


def signatures(rows, f, corpora, runtime_roots):
    result={}
    for row in rows:
        key=key_of(row)
        require(key not in result,"duplicate native case/round")
        result[key]=case_signature(row,f,corpora[key[0]],runtime_roots[key[0]])
    required={(lang,case,n) for lang in LANGS for case in CASE_IDS[lang] for n in (1,2)}
    require(set(result)==required,"actual 20 case/round executions required")
    require(sum(len(v["packets"]) for v in result.values())==112,"actual 112 packets/engine required")
    return [result[k] for k in sorted(result)]


def compare(actual, expected):
    out=[]
    a={tuple(r["key"]):r for r in actual}
    b={tuple(r["key"]):r for r in expected}
    require(set(a)==set(b),"different case inventory")
    for key in sorted(a):
        va,vb=a[key],b[key]
        if va["discoverySHA256"]!=vb["discoverySHA256"]:
            out.append({"case":list(key),"field":"full-discovery"})
        ap={tuple(p["key"]):p for p in va["packets"]}
        bp={tuple(p["key"]):p for p in vb["packets"]}
        require(set(ap)==set(bp),"different packet inventory")
        for pk in sorted(ap):
            changed=sorted(k for k in ap[pk] if ap[pk][k]!=bp[pk][k])
            if changed:
                out.append({"case":list(key),"packet":list(pk),"fields":changed})
    return out


def same_run_raw(a,b):
    # Same root across the two actual engine runs: do not normalize anything
    # or allow packet byte/metadata differences here.
    def map_rows(rows):
        return {key_of(r):{k:v for k,v in r["measurement"].items() if k not in ("openMs","briefingMs","packets")}
                    | {"packets":[{k:v for k,v in p.items() if k!="assemblyMs"} for p in r["measurement"]["packets"]]}
                for r in rows}
    return map_rows(a)==map_rows(b)


def make_corpora(args,permitted):
    return {"Rust":Corpus(args.nova,"Rust",permitted["Rust"]),
            "TS":Corpus(args.vega,"TS",permitted["TS"])}


def generate(args,f):
    require(sha(args.artifact.read_bytes())==ARTIFACT_SHA,"wrong official artifact bytes")
    with zipfile.ZipFile(args.artifact) as archive:
        require(archive.read("ground-truth.json")== (HERE/"real-repository-cases.json").read_bytes(),"official fixture differs")
        rows=[row for lang in LANGS for row in read_rows(archive.read(f"after-{lang.lower()}.jsonl"))]
        old=[row for lang in LANGS for row in read_rows(archive.read(f"before-{lang.lower()}.jsonl"))]
    permitted={lang:set() for lang in LANGS}
    for row in rows:
        for p in row["measurement"]["packets"]:
            permitted[row["language"]].update(p["result"]["actualPacketFiles"])
    for c in f["corpora"]:
        for case in c["cases"]:
            permitted[c["language"]].update(g["file"] for g in case["gold"])
    corpora=make_corpora(args,permitted)
    exp=signatures(rows,f,corpora,OLD_RUNTIME_ROOT)
    red=signatures(old,f,corpora,OLD_RUNTIME_ROOT)
    differences=compare(red,exp)
    require(len(differences)==8 and all(d["case"][1]=="ts-wait-idle" and d["packet"][0]=="primary-only" for d in differences),
            "actual before-engine negative control must fail only the 8 real waitIdle packets")
    require(not compare(exp,exp),"actual after-engine identity control failed")
    source={lang:corpora[lang].provenance for lang in LANGS}
    require(sum(map(len,source.values()))==15,"actual source inventory expected 15 files")
    frozen={"officialArtifactSHA256":ARTIFACT_SHA,"officialRun":52311062576,"officialArtifact":18056881410,
        "fixtureSHA256":FIXTURE_SHA,"baseEngine":BASE_ENGINE,"sourceProvenance":source,"cases":exp}
    args.expected.write_text(json.dumps(frozen,indent=2,ensure_ascii=False)+"\n",encoding="utf-8")
    print(json.dumps({"cases":len(exp),"packets":112,"sourceFiles":15,
         "actualBeforeNegativeMismatchPackets":differences,"actualAfterIdentityMismatches":0},ensure_ascii=False))


def verify(args,f):
    expected=json.loads(args.expected.read_text(encoding="utf-8"))
    require((expected["officialArtifactSHA256"],expected["fixtureSHA256"],expected["baseEngine"])==
           (ARTIFACT_SHA,FIXTURE_SHA,BASE_ENGINE),"frozen actual after-engine provenance mismatch")
    require(len(expected["cases"])==20 and sum(len(r["packets"]) for r in expected["cases"])==112,
            "frozen old case or packet count changed")
    permitted={lang:set(expected["sourceProvenance"][lang]) for lang in LANGS}
    corpora=make_corpora(args,permitted)
    runtime_roots={lang:str(corpora[lang].root).replace("\\","/") for lang in LANGS}
    baseline=[];candidate=[]
    for lang in LANGS:
        baseline.extend(read_rows((args.output/f"baseline-{lang.lower()}.jsonl").read_bytes()))
        candidate.extend(read_rows((args.output/f"candidate-{lang.lower()}.jsonl").read_bytes()))
    a=signatures(baseline,f,corpora,runtime_roots)
    b=signatures(candidate,f,corpora,runtime_roots)
    require(all(corpora[lang].provenance==expected["sourceProvenance"][lang] for lang in LANGS),
            "public source inventory or bytes changed")
    result={"baselineVsPriorFormalAfter":compare(a,expected["cases"]),
            "candidateVsPriorFormalAfter":compare(b,expected["cases"]),
            "candidateVsSameRunBaseline":compare(b,a),
            "exactSameRunRawPacketsAndDiscovery":same_run_raw(baseline,candidate),
            "actualCasePairs":20,"actualPacketsAcrossBothEngines":224,
            "actualSourceCoordinatesAcrossBothEngines":sum(p["sourceRows"] for r in a+b for p in r["packets"]),
            "realModelRequests":0,"priorNativeAfterEngine":BASE_ENGINE}
    (args.output/"strict-replay-result.json").write_text(json.dumps(result,indent=2)+"\n",encoding="utf-8")
    print("STRICT_158_REPLAY "+json.dumps(result),flush=True)
    require(not any(result[k] for k in ("baselineVsPriorFormalAfter","candidateVsPriorFormalAfter","candidateVsSameRunBaseline"))
            and result["exactSameRunRawPacketsAndDiscovery"],"HOLD: actual strict #158 packet/discovery changed")


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--nova",type=Path,required=True)
    parser.add_argument("--vega",type=Path,required=True)
    parser.add_argument("--expected",type=Path,required=True)
    mode=parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--artifact",type=Path)
    mode.add_argument("--output",type=Path)
    args=parser.parse_args()
    f=load_fixture()
    if args.artifact:
        generate(args,f)
    else:
        verify(args,f)


if __name__=="__main__":
    main()
