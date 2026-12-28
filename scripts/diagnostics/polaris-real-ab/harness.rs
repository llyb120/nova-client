#![allow(dead_code, unused_imports)]
// Actual production context modules are copied byte-for-byte from their
// pinned Git commits. This is the only crate-level symbol they reference.
pub const SCRATCH_MARK: &str = "Nova-scratch";
mod context;

use context::explore::{Assembled, CompactAssembleOptions, Selection, Workspace};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Instant;

fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}
fn elapsed(t: Instant) -> f64 { t.elapsed().as_secs_f64() * 1000.0 }
fn git(root: &Path, args: &[&str]) -> String {
    let out=Command::new("git").current_dir(root).args(args).output().expect("git");
    assert!(out.status.success(), "failed local git metadata query");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}
fn strs(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|s|s.as_str().unwrap().to_owned()).collect()
}
fn safe_source(root: &Path, rel: &str) -> Option<PathBuf> {
    let p=Path::new(rel);
    if p.is_absolute() || !p.components().all(|c| matches!(c,Component::Normal(_))) {
        return None;
    }
    let f=dunce::canonicalize(root.join(p)).ok()?;
    if f.starts_with(root) && f.is_file() {Some(f)} else {None}
}
fn check_gold(root: &Path, gold: &[Value]) {
    for g in gold {
        let file=g["file"].as_str().unwrap();
        let (start,end)=(g["start"].as_u64().unwrap() as usize,g["end"].as_u64().unwrap() as usize);
        let blob=git(root,&["rev-parse",&format!("HEAD:{file}")]);
        assert_eq!(blob,g["blob"].as_str().unwrap(),"wrong corpus blob for {file}");
        let text=std::fs::read_to_string(safe_source(root,file).unwrap()).unwrap();
        let lines:Vec<_>=text.lines().collect();
        let actual=lines[start-1..end].join("\n");
        assert_eq!(actual,strs(&g["lines"]).join("\n"),"real source differs: {file}:{start}-{end}");
        assert_eq!(hash(&actual),g["sha256"].as_str().unwrap(),"gold hash mismatch");
    }
}
fn rel_from_header(root: &Path, header: &str) -> Option<String> {
    let normalized=header.replace('\\',"/");
    let path=Path::new(&normalized);
    let rel=if path.is_absolute() {
        // Do not resolve an arbitrary header outside the authorized corpus.
        path.strip_prefix(root).ok()?.to_string_lossy().replace('\\',"/")
    } else {normalized};
    safe_source(root,&rel)?;
    Some(rel)
}
fn offer(sel: &[Selection], gold: &Value) -> Value {
    let file=gold["file"].as_str().unwrap();
    let symbol=gold["symbol"].as_str().unwrap();
    let line=gold["start"].as_u64().unwrap() as usize;
    let mut exact=Vec::new(); let mut same_file=Vec::new();
    for (i,s) in sel.iter().enumerate() {
        if s.file.replace('\\',"/") != file {continue}
        same_file.push(i+1);
        if s.symbols.iter().any(|n|n==symbol || n.rsplit("::").next()==Some(symbol))
            || matches!((s.start,s.end),(Some(a),Some(b)) if a<=line && line<=b) {
            exact.push(i+1);
        }
    }
    json!({"symbolOrRange":exact,"fileOnlyOrExact":same_file})
}
fn coverage(root: &Path, gold: &[Value], assembled: &Assembled, compact: bool) -> Value {
    // A map or signature alone is not body coverage. The text at each actual
    // numbered source coordinate must be identical to the corpus.
    let mut found:BTreeMap<(String,usize),Vec<String>>=BTreeMap::new();
    let mut bad_headers=Vec::new();
    for section in assembled.text.split("\n## ").skip(1) {
        let Some((header,body))=section.split_once('\n') else {continue};
        let Some((path,range))=header.rsplit_once(':') else {continue};
        let Some((a,b))=range.split_once('-') else {continue};
        let (Ok(a),Ok(b))=(a.parse::<usize>(),b.parse::<usize>()) else {continue};
        let Some(rel)=rel_from_header(root,path) else {
            bad_headers.push(header.to_owned()); continue;
        };
        for (i,row) in body.lines().enumerate() {
            let (number,original)=if compact {
                let Some((n,raw))=row.split_once('|') else {continue};
                let Ok(n)=n.parse::<usize>() else {continue};
                (n,raw)
            } else {(a+i,row)};
            if number<a || number>b {continue}
            found.entry((rel.clone(),number)).or_default().push(original.to_owned());
        }
    }
    let mut expected=BTreeSet::new();
    let mut results=Vec::new();
    for g in gold {
        let file=g["file"].as_str().unwrap();
        let start=g["start"].as_u64().unwrap() as usize;
        let expected_lines=strs(&g["lines"]);
        let mut missing=Vec::new();
        for (i,want) in expected_lines.iter().enumerate() {
            let key=(file.to_owned(),start+i);
            expected.insert(key.clone());
            if !found.get(&key).is_some_and(|rows|rows.iter().any(|r|r==want)) {missing.push(start+i)}
        }
        results.push(json!({"file":file,"symbol":g["symbol"],"start":start,"required":expected_lines.len(),
            "exact":expected_lines.len()-missing.len(),"missingSourceLines":missing}));
    }
    let mut mismatch=0; let mut dups=0; let mut outside=0;
    let mut sources:BTreeMap<String,Vec<String>>=BTreeMap::new();
    for ((file,number), rows) in &found {
        if !sources.contains_key(file) {
            let text=std::fs::read_to_string(safe_source(root,file).expect("verified source")).unwrap();
            sources.insert(file.clone(),text.lines().map(str::to_owned).collect());
        }
        let want=sources[file].get(number.saturating_sub(1));
        mismatch+=rows.iter().filter(|row|want!=Some(*row)).count();
        dups+=rows.len().saturating_sub(1);
        if !expected.contains(&(file.clone(),*number)) {outside+=1;}
    }
    json!({"perSpan":results,"missingSpans":results.iter().filter(|r|r["missingSourceLines"].as_array().is_some_and(|a|!a.is_empty())).count(),
        "nonGoldSourceCoordinates":outside,"nonVerbatimRowsOrTruncation":mismatch,"duplicateCoordinates":dups,"unresolvedHeaders":bad_headers,
        "actualPacketFiles":sources.keys().collect::<Vec<_>>(),"fileCount":assembled.file_count,"blockCount":assembled.block_count,
        "bytes":assembled.text.len(),"packetSha256":hash(&assembled.text),"packet":assembled.text})
}
fn run_case(root:&Path, case:&Value, budget:usize, round:usize) -> Value {
    let task=case["task"].as_str().unwrap();
    let gold=case["gold"].as_array().unwrap();
    check_gold(root,gold);
    let t=Instant::now();
    let ws=Workspace::open(root,None,&strs(&case["explicit"])).unwrap();
    let open_ms=elapsed(t);
    let t=Instant::now();
    let brief=ws.briefing(task,&strs(&case["keywords"]));
    let briefing_ms=elapsed(t);
    let direct=brief.direct.clone().into_iter().collect::<Vec<_>>();
    let offers:Vec<_>=gold.iter().map(|g|json!({
        "file":g["file"],"symbol":g["symbol"],"direct":offer(&direct,g),
        "candidates":offer(&brief.candidates,g),"related":offer(&brief.related,g),
        "preflight":offer(&brief.preflight_selections,g)
    })).collect();
    let hint=if let Some(check)=case.get("staticHintCheck") {
        let caller=check["caller"].as_str().unwrap();
        let prefix=format!("{}:{}-",check["proof"]["file"].as_str().unwrap(),
            gold.iter().find(|g|g["symbol"]==caller).unwrap()["start"].as_u64().unwrap());
        let rows:Vec<_>=brief.text.lines().filter(|l|l.starts_with("[#") &&
            l.split_once("] ").is_some_and(|(_,tail)|tail.starts_with(&prefix))).collect();
        let target=check["forbiddenResolvedTarget"].as_str().unwrap();
        let names:Vec<_>=rows.iter().filter_map(|r|r.split_once('→').map(|(_,h)|h)).flat_map(|h|h.split(',').map(str::trim)).collect();
        json!({"offeredRows":rows,"resolvedHintNames":names,"forbiddenTargetPresent":if rows.is_empty(){None}else{Some(names.contains(&target))}})
    } else {Value::Null};
    let mut variants=Vec::new();
    if !direct.is_empty() {variants.push(("actual-direct".to_owned(),direct));}
    for variant in case["variants"].as_array().unwrap() {
        let s:Vec<Selection>=serde_json::from_value(variant["select"].clone()).unwrap();
        variants.push((variant["name"].as_str().unwrap().to_owned(),s));
    }
    let mut packets=Vec::new();
    for (name,selections) in variants {
        // Two separately recorded controls. A fixed selection is supplied by
        // the oracle, not a simulated model. Also replay the exact existing
        // native post-selection supplement rule in polaris_agent.rs:896-908
        // (identical on both pinned engines), to distinguish candidates from
        // the actual host's related-selection assembly behavior.
        let mut host_selections=selections.clone();
        for sel in brief.related.iter().cloned() {
            if !host_selections.iter().any(|prior| prior.file == sel.file
                && !sel.symbols.is_empty() && sel.symbols.iter().all(|name| prior.symbols.contains(name))) {
                host_selections.push(sel);
            }
        }
        let mut host_notes=Vec::new();
        if host_selections.is_empty() && !brief.preflight_selections.is_empty() {
            host_notes.push("轻量模型未返回显式 select，已回退至本地预探测命中的真实源码。".to_owned());
            host_selections.extend(brief.preflight_selections.iter().cloned());
        }
        let controls=[("selection-only",&selections,&[][..]),("host-related",&host_selections,host_notes.as_slice())];
        for (control,selected,notes) in controls {
            for compact in [true,false] {
                let t=Instant::now();
                let result=if compact {
                    ws.assemble_compact(selected,notes,CompactAssembleOptions{task,max_total_bytes:budget,want_tests:false})
                } else {
                    ws.assemble_focused(selected,notes,&brief.evidence)
                };
                let assembly_ms=elapsed(t);
                let value=match result {
                    Ok(output)=>coverage(root,gold,&output,compact),
                    Err(e)=>json!({"error":e})
                };
                packets.push(json!({"variant":name,"control":control,"mode":if compact{"compact"}else{"focused"},
                    "selection":selected,"assemblyMs":assembly_ms,"result":value}));
            }
        }
    }
    json!({"case":case["id"],"goal":case["goal"],"round":round,"workspaceFiles":ws.files.len(),
        "openMs":open_ms,"briefingMs":briefing_ms,"directShortcut":brief.direct.is_some(),
        "realModelRequests":0,"selectorNeededIfNoDirect":brief.direct.is_none(),
        "offerCoverage":offers,"candidateRows":brief.candidates,"related":brief.related,
        "preflight":brief.preflight_selections,"brief":brief.text,"staticHint":hint,"packets":packets})
}
fn main() {
    let mut args=std::env::args().skip(1);
    let root=dunce::canonicalize(args.next().expect("authorized real Git corpus directory")).unwrap();
    let fixture=args.next().expect("fixture JSON");
    let language=args.next().expect("Rust or TS");
    let repeats=args.next().map(|v|v.parse::<usize>().unwrap()).unwrap_or(1).clamp(1,3);
    assert!(args.next().is_none());
    let fixture:Value=serde_json::from_str(&std::fs::read_to_string(fixture).unwrap()).unwrap();
    let corpus=fixture["corpora"].as_array().unwrap().iter().find(|c|c["language"]==language.as_str()).unwrap();
    let commit=git(&root,&["rev-parse","HEAD"]);let tree=git(&root,&["rev-parse","HEAD^{tree}"]);
    assert_eq!(commit,corpus["commit"].as_str().unwrap());assert_eq!(tree,corpus["tree"].as_str().unwrap());
    assert!(git(&root,&["status","--porcelain"]).is_empty(),"use a clean isolated real source worktree");
    let budget=fixture["compactBudgetBytes"].as_u64().unwrap() as usize;
    for round in 0..repeats {
        for case in corpus["cases"].as_array().unwrap() {
            let result=run_case(&root,case,budget,round+1);
            println!("{}",json!({"engine":env!("CARGO_BIN_NAME"),"language":language,"corpusCommit":commit,
                "compactBudgetBytes":budget,"scope":"actual local Workspace retrieval and fixed selection assembly; no LLM/production wrapper","measurement":result}));
        }
    }
}