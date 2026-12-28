#!/usr/bin/env python3
"""Summarize actual native diagnostic JSONL; never synthesize measurements."""
import json
import os
import re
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
        "unresolvedHeaders": result["unresolvedHeaders"],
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


def packet_coordinate_rows(packet):
    """Recover identity AND exact source text from actual engine packet sections.

    The native harness independently checks each numbered row against the
    pinned repository and reports all unresolved source headers. Absolute
    focused headers are matched only to that verified packet file inventory,
    never used to read arbitrary paths. Non-source headings are excluded.
    """
    result = packet["result"]
    require(result["unresolvedHeaders"] == [], "unresolved native source header")
    files = result["actualPacketFiles"]
    rows = {}
    sections = set()
    for section in result["packet"].split("\n## ")[1:]:
        header, separator, body = section.partition("\n")
        match = re.fullmatch(r"(.+):([0-9]+)-([0-9]+)", header)
        if not match:
            continue
        require(separator != "", "source header lacks body")
        path, first, last = match.groups()
        path, first, last = path.replace("\\", "/"), int(first), int(last)
        matches = [name for name in files
                   if path == name or (path.startswith("/") and path.endswith("/" + name))]
        require(len(matches) == 1 and 1 <= first <= last, "ambiguous source header")
        file = matches[0]
        sections.add(file)
        # Rust str::lines omits exactly the final empty row; do not treat
        # Unicode line separators inside real source as physical newlines.
        lines = body.split("\n")
        if lines and lines[-1] == "":
            lines.pop()
        for offset, line in enumerate(lines):
            if line.endswith("\r"):
                line = line[:-1]
            if packet["mode"] == "compact":
                number, delimiter, text = line.partition("|")
                if not delimiter or not re.fullmatch(r"[0-9]+", number):
                    continue
                number = int(number)
            else:
                number, text = first + offset, line
            if first <= number <= last:
                key = (file, number)
                require(key not in rows, "duplicate actual source coordinate")
                rows[key] = text
    require(sections == set(files), "source packet file inventory mismatch")
    return rows


def same_owner_gate(all_rows, native_rows, fixture):
    """Check actual old/new full discovery and exact packet source identity."""
    errors = []
    pairs = {}
    raw_pairs = {}
    for row in all_rows:
        key = (row["language"], row["case"], row["round"])
        pairs.setdefault(key, {})[row["engine"]] = row
    for row in native_rows:
        data = row["measurement"]
        key = (row["language"], data["case"], data["round"])
        raw_pairs.setdefault(key, {})[row["engine"]] = data
    require(set(raw_pairs) == set(pairs), "native/summary pairing mismatch")
    gold_case = next(c for group in fixture["corpora"] for c in group["cases"]
                     if c["id"] == "ts-wait-idle")
    gold = {(g["file"], g["start"] + i): line
            for g in gold_case["gold"] for i, line in enumerate(g["lines"])}
    require(len(gold) == 44, "waitIdle frozen gold coordinates changed")
    missing_gold = {("server/core/engine.ts", n) for n in
                    (637, 638, 639, 644, 645, 646, 647, 648, 649, 650)}
    require(missing_gold <= set(gold), "missing expected callable coordinates not gold")
    changed = 0
    unchanged = 0
    for key, pair in pairs.items():
        a, b = pair["before"], pair["after"]
        ra, rb = raw_pairs[key]["before"], raw_pairs[key]["after"]
        label = "/".join(map(str, key))
        # Compare actual full candidate/related/preflight/briefing (including
        # graph hints) and discovery rows, not only coverage counts. Only
        # measured timing and the separately checked packets may differ.
        compare_discovery = lambda x: {k: v for k, v in x.items()
                                       if k not in ("openMs", "briefingMs", "packets")}
        da, db = compare_discovery(ra), compare_discovery(rb)
        if da != db:
            fields = sorted(k for k in set(da) | set(db)
                            if k not in da or k not in db or da[k] != db[k])
            errors.append(f"{label}: unexpectedly changed full discovery fields {fields}")

        def packet_key(p):
            return (p["variant"], p["control"], p["mode"])
        ap = {packet_key(p): p for p in a["packets"]}
        bp = {packet_key(p): p for p in b["packets"]}
        arp = {packet_key(p): p for p in ra["packets"]}
        brp = {packet_key(p): p for p in rb["packets"]}
        if not (set(ap) == set(bp) == set(arp) == set(brp) and
                len(ap) == len(a["packets"]) == len(ra["packets"]) and
                len(bp) == len(b["packets"]) == len(rb["packets"])):
            errors.append(f"{label}: unequal or duplicated packet variants")
            continue
        for pk in ap:
            old, new = ap[pk], bp[pk]
            old_native, new_native = arp[pk], brp[pk]
            p_label = label + "/" + "/".join(pk)
            if old_native["selection"] != new_native["selection"]:
                errors.append(f"{p_label}: actual selected source ranges changed")
            if any("error" in p or p.get("nonVerbatimRowsOrTruncation") != 0 or
                   p.get("duplicateCoordinates") != 0 or p.get("unresolvedHeaders") != []
                   for p in (old, new)):
                errors.append(f"{p_label}: assembly error, non-verbatim/duplicate source, or unresolved header")
                continue
            target = key[1] == "ts-wait-idle" and pk[0] == "primary-only"
            if target:
                changed += 1
                if (old["exact"], old["required"], old["missingSpans"]) != (34, 44, 2):
                    errors.append(f"{p_label}: old real waitIdle baseline differs from 34/44")
                if old["missingBySymbol"] != {
                    "server/core/engine.ts:isDraining": [637, 638, 639],
                    "server/core/engine.ts:flushPendingPersistence": [644, 645, 646, 647, 648, 649, 650]
                }:
                    errors.append(f"{p_label}: old missing-source proof mismatch")
                try:
                    old_rows = packet_coordinate_rows(old_native)
                    new_rows = packet_coordinate_rows(new_native)
                    old_non_gold = set(old_rows) - set(gold)
                    new_non_gold = set(new_rows) - set(gold)
                    require(len(old_non_gold) == old["nonGoldCoordinates"] and
                            len(new_non_gold) == new["nonGoldCoordinates"],
                            "actual non-gold coordinate count disagrees with native harness")
                    require(set(gold) - set(old_rows) == missing_gold and
                            all(old_rows[k] == gold[k] for k in set(old_rows) & set(gold)),
                            "actual old exact-gold coordinate/text mismatch")
                    problems = []
                    if (new["exact"], new["required"], new["missingSpans"]) != (44, 44, 0):
                        problems.append("real new waitIdle not fully covered")
                    if old_non_gold != new_non_gold:
                        problems.append("non-gold coordinate identity changed")
                    if not (set(new_rows) - set(old_rows) == missing_gold and
                            set(old_rows) <= set(new_rows) and
                            all(new_rows[k] == v for k, v in old_rows.items()) and
                            all(new_rows.get(k) == v for k, v in gold.items())):
                        problems.append("added source must be exactly the ten frozen missing gold lines, with every prior row preserved")
                    if not 0 < new["packetBytes"] - old["packetBytes"] <= 1024:
                        problems.append("unexpected packet growth")
                    if pk[2] == "compact" and new["packetBytes"] > fixture["compactBudgetBytes"]:
                        problems.append("compact budget exceeded")
                    if problems:
                        errors.append(f"{p_label}: " + "; ".join(problems))
                except RuntimeError as e:
                    errors.append(f"{p_label}: {e}")
            else:
                unchanged += 1
                if old["packetSha256"] != new["packetSha256"]:
                    errors.append(f"{p_label}: unrelated source packet changed")
        if key[1] == "ts-wait-idle":
            for engine, row in pair.items():
                h = row["staticHint"]
                if h["forbiddenTargetPresent"] is not False or set(h["resolvedHintNames"]) != {
                    "isDraining", "flushPendingPersistence"
                }:
                    errors.append(f"{label}/{engine}: graph owner or false resolve changed")
    if changed != 8 or unchanged != 104:
        errors.append(f"expected eight target and 104 unchanged packet pairs, got {changed}/{unchanged}")
    return {"passed": not errors, "targetPairs": changed,
            "unchangedControlPairs": unchanged, "failures": errors}

def main():
    out = Path(sys.argv[1])
    fixture = json.loads((out / "ground-truth.json").read_text(encoding="utf-8"))
    corpus = {c["language"]: c for c in fixture["corpora"]}
    all_rows = []
    native_rows = []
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
                native_rows.append(row)
                all_rows.append(summarize_row(row))
    require(len(all_rows) == 40, "incomplete native A/B")
    quality = same_owner_gate(all_rows, native_rows, fixture)
    summary = {
        "scope": "actual native Workspace::open/briefing and assembly; fixed selections are not model output",
        "enginePins": fixture["engines"],
        "corpusPins": {lang: {"commit": c["commit"], "tree": c["tree"]} for lang, c in corpus.items()},
        "diagnosticComplete": True,
        "sameOwnerQualityGate": quality,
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
    lines.extend(["", "## Same-owner actual regression gate",
                  f"- Target packet pairs: {quality['targetPairs']}; other byte-identical control pairs required: {quality['unchangedControlPairs']}",
                  f"- {'PASS' if quality['passed'] else 'HOLD'}"])
    lines.extend(f"- {failure}" for failure in quality["failures"])
    markdown = "\n".join(lines) + "\n"
    (out / "summary.md").write_text(markdown, encoding="utf-8")
    print(markdown, flush=True)
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(path, "a", encoding="utf-8") as f:
            f.write(markdown)
    require(quality["passed"],"same-owner actual corpus regression gate failed; see summary and raw artifacts")


if __name__ == "__main__":
    main()