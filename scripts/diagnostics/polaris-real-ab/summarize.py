#!/usr/bin/env python3
"""Summarize actual native diagnostic JSONL; never synthesize measurements."""
import json
import os
from pathlib import Path
import sys


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def packet_stats(packet):
    result = packet["result"]
    if "error" in result:
        return {"error": result["error"], "assemblyMs": packet["assemblyMs"]}
    spans = result["perSpan"]
    return {
        "exact": sum(s["exact"] for s in spans),
        "required": sum(s["required"] for s in spans),
        "missingSpans": result["missingSpans"],
        "missingBySymbol": {
            f"{s['file']}:{s['symbol']}": s["missingSourceLines"]
            for s in spans if s["missingSourceLines"]
        },
        "nonGoldCoordinates": result["nonGoldSourceCoordinates"],
        "nonVerbatimRowsOrTruncation": result["nonVerbatimRowsOrTruncation"],
        "duplicateCoordinates": result["duplicateCoordinates"],
        "fileCount": result["fileCount"],
        "packetBytes": result["bytes"],
        "packetSha256": result["packetSha256"],
        "assemblyMs": packet["assemblyMs"],
    }


def cover(offers, category):
    return sum(bool(o[category]["symbolOrRange"]) for o in offers)


def summarize_row(row):
    data = row["measurement"]
    offers = data["offerCoverage"]
    return {
        "engine": row["engine"], "language": row["language"], "corpusCommit": row["corpusCommit"],
        "case": data["case"], "goal": data["goal"], "round": data["round"],
        "workspaceFiles": data["workspaceFiles"], "openMs": data["openMs"], "briefingMs": data["briefingMs"],
        "directShortcut": data["directShortcut"], "selectorNeededIfNoDirect": data["selectorNeededIfNoDirect"],
        "realModelRequests": data["realModelRequests"],
        "requiredSpans": len(offers),
        "candidateSymbolOrRange": cover(offers, "candidates"),
        "relatedSymbolOrRange": cover(offers, "related"),
        "preflightSymbolOrRange": cover(offers, "preflight"),
        "directSymbolOrRange": cover(offers, "direct"),
        "anyOfferedOrHostDiscovery": sum(
            any(o[c]["symbolOrRange"] for c in ("direct", "candidates", "related", "preflight"))
            for o in offers
        ),
        "missingCandidateSymbols": [f"{o['file']}:{o['symbol']}" for o in offers
                                    if not o["candidates"]["symbolOrRange"]],
        "staticHint": data["staticHint"],
        "packets": [
            {"variant": p["variant"], "control": p["control"], "mode": p["mode"], **packet_stats(p)}
            for p in data["packets"]
        ],
    }


def preferred(row, mode):
    variants = row["packets"]
    chosen = "actual-direct" if row["directShortcut"] else variants[0]["variant"]
    return next(p for p in variants if p["variant"] == chosen and
                p["control"] == "host-related" and p["mode"] == mode)


def text_cell(v):
    if "error" in v:
        return "ERR"
    return f"{v['exact']}/{v['required']}; {v['missingSpans']}"


def main():
    out = Path(sys.argv[1])
    fixture = json.loads((out / "ground-truth.json").read_text(encoding="utf-8"))
    corpus = {c["language"]: c for c in fixture["corpora"]}
    all_rows = []
    for engine in ("before", "after"):
        for language in ("Rust", "TS"):
            path = out / f"{engine}-{language.lower()}.jsonl"
            rows = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line]
            actual = {(r["measurement"]["case"], r["measurement"]["round"]) for r in rows}
            wanted = {(c["id"], k) for c in corpus[language]["cases"] for k in (1, 2)}
            require(len(rows) == len(wanted) and actual == wanted,
                    f"diagnostic results missing or duplicated: {engine} {language}")
            for row in rows:
                require(row["engine"] == engine and row["language"] == language and
                        row["corpusCommit"] == corpus[language]["commit"],
                        "measurement belongs to wrong pinned corpus")
                require(row["measurement"]["realModelRequests"] == 0, "unexpected model request")
                all_rows.append(summarize_row(row))
    require(len(all_rows) == 40, "incomplete native A/B")
    summary = {
        "scope": "actual native Workspace::open/briefing and assembly; fixed selections are not model output",
        "enginePins": fixture["engines"],
        "corpusPins": {lang: {"commit": c["commit"], "tree": c["tree"]} for lang, c in corpus.items()},
        "diagnosticComplete": True,
        "nativeCaseExecutions": len(all_rows),
        "measurements": all_rows,
        "interpretation": {
            "candidate": "candidate symbol or source range covering requested start; file-only tracked separately in raw results",
            "host": "related supplemented fixed or actual direct selection, not model-chosen first reply",
            "missing": "missing exact required source span, not actual calls/rounds",
            "extra": "non-gold valid source coordinates are not automatically wrong",
        },
    }
    (out / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
    by_key = {(r["language"], r["case"], r["engine"], r["round"]): r for r in all_rows}
    lines = [
        "# Actual native Polaris real-repository diagnostic",
        "",
        "40 actual case executions (10 fixed public repository tasks × 2 engine revisions × 2 local rounds), no provider or model called.",
        "",
        "Engine before: " + fixture["engines"]["before"] + "; after: " + fixture["engines"]["after"] + ".",
        "Same pinned public Nova Rust and Vega TS corpora for both engines. Timings are local retrieval/assembly only.",
        "",
        "Candidate column is symbol/range coverage, not complete body or semantic success. Host packet column is exact source lines / required lines; missing source spans. A non-direct case uses the fixed oracle's first selection followed by the actual native related-supplement rule, not a model response.",
        "",
        "| Language / case | Candidate A → B | Related A → B | Direct A → B | Host compact A → B | Host focused A → B | Brief ms A → B (round 1; round 2) |",
        "|---|---:|---:|---:|---|---|---|",
    ]
    for language, c in corpus.items():
        for case in c["cases"]:
            a = by_key[language, case["id"], "before", 1]
            b = by_key[language, case["id"], "after", 1]
            a2 = by_key[language, case["id"], "before", 2]
            b2 = by_key[language, case["id"], "after", 2]
            n = a["requiredSpans"]
            times = f"{a['briefingMs']:.1f} → {b['briefingMs']:.1f}; {a2['briefingMs']:.1f} → {b2['briefingMs']:.1f}"
            lines.append(
                f"| {language} / {case['id']} | {a['candidateSymbolOrRange']}/{n} → {b['candidateSymbolOrRange']}/{n} | "
                f"{a['relatedSymbolOrRange']}/{n} → {b['relatedSymbolOrRange']}/{n} | "
                f"{a['directShortcut']} → {b['directShortcut']} | "
                f"{text_cell(preferred(a, 'compact'))} → {text_cell(preferred(b, 'compact'))} | "
                f"{text_cell(preferred(a, 'focused'))} → {text_cell(preferred(b, 'focused'))} | {times} |"
            )
    lines.extend(["", "## Actual seven-name candidate gaps and waitIdle hint"])
    for row in all_rows:
        if row["round"] != 1:
            continue
        if row["case"].endswith("-file-cap"):
            lines.append(f"- {row['engine']} {row['case']} candidate gaps: " +
                         (", ".join(row["missingCandidateSymbols"]) or "none"))
        if row["case"] == "ts-wait-idle":
            hint = row["staticHint"]
            lines.append(f"- {row['engine']} waitIdle resolved hint target resolve present: "
                         f"{hint['forbiddenTargetPresent']}; actual resolved hint names: {hint['resolvedHintNames']}")
    lines.extend(["", "Detailed raw JSONL and summary.json retain all selected coordinates, actual emitted code and per-packet timing; no user data. A successful diagnostic execution does not mean all quality checks passed."])
    markdown = "\n".join(lines) + "\n"
    (out / "summary.md").write_text(markdown, encoding="utf-8")
    print(markdown, flush=True)
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(path, "a", encoding="utf-8") as f:
            f.write(markdown)


if __name__ == "__main__":
    main()