#![allow(dead_code, unused_imports)]
pub const SCRATCH_MARK: &str = "Nova-scratch";
mod context;

use context::explore::{Assembled, Selection, Workspace};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::{BTreeMap, BTreeSet}, fs, io, path::{Path, PathBuf}, sync::atomic::{AtomicUsize, Ordering}, time::Instant};

// Only a fixture shim, not part of the production retrieval implementation.
// The original test's tempfile call retains create/drop semantics within a
// newly allocated diagnostic root; no general filesystem discovery.
mod tempfile {
    use super::*;
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    pub struct TempDir(PathBuf);
    impl TempDir {
        pub fn path(&self) -> &Path { &self.0 }
    }
    impl Drop for TempDir {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }
    pub fn tempdir() -> io::Result<TempDir> {
        let root = PathBuf::from(std::env::var_os("POLARIS_ARCHITECTURE_FIXTURE_TMP").unwrap());
        let p = root.join(format!("case-{}",NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&p)?;
        Ok(TempDir(p))
    }
}
// Generated from the pinned original regression, no assertion or body
// changes: only remove the test attribute to invoke it inside the harness.
include!("original-test.rs");

fn hash(data: &str) -> String {
    format!("{:x}", Sha256::digest(data.as_bytes()))
}
fn elapsed(t: Instant) -> f64 { t.elapsed().as_secs_f64()*1000.0 }
fn safe_sources(root: &Path, paths: &[String]) -> BTreeMap<String, Vec<String>> {
    paths.iter().map(|path| {
        let file = dunce::canonicalize(root.join(path)).unwrap();
        assert!(file.starts_with(root), "source escaped diagnostic fixture");
        (path.clone(), fs::read_to_string(file).unwrap().lines().map(str::to_owned).collect())
    }).collect()
}
fn coverage(root: &Path, sources: &BTreeMap<String, Vec<String>>, gold: &[Value], out: &Assembled) -> Value {
    let mut found = BTreeMap::<(String,usize),String>::new();
    let mut headers = Vec::new();
    let mut unresolved = Vec::new();
    let mut nonverbatim = Vec::new();
    let mut duplicates = Vec::new();
    // Once a real scoped header is recognized, consume exactly its declared
    // source lines: raw Rust strings/comments may contain Markdown headings.
    // Do not accidentally split a verbatim source block on such text.
    let packet_rows=out.text.lines().collect::<Vec<_>>();
    let mut cursor=0usize;
    while cursor<packet_rows.len() {
        let row=packet_rows[cursor];
        cursor+=1;
        let Some(head)=row.strip_prefix("## ") else {continue};
        let Some((file,range))=head.rsplit_once(':') else {continue};
        let Some((a,b))=range.split_once('-') else {continue};
        let (Ok(a),Ok(b))=(a.parse::<usize>(),b.parse::<usize>()) else {continue};
        let normal=file.replace('\\',"/");
        let p=Path::new(&normal);
        let rel=if p.is_absolute() {p.strip_prefix(root).ok().map(|r|r.to_string_lossy().into_owned())} else {Some(normal.clone())};
        let Some(rel)=rel.filter(|r| sources.contains_key(r)) else {unresolved.push(head);continue};
        let lines=&sources[&rel];
        if a==0 || b<a || b>lines.len() {unresolved.push(head);continue}
        headers.push(json!({"file":rel,"start":a,"end":b}));
        for (i,expected) in lines[a-1..b].iter().enumerate() {
            let actual=packet_rows.get(cursor+i).copied();
            if actual != Some(expected.as_str()) {
                nonverbatim.push(json!({"file":rel,"line":a+i}));
                continue
            }
            if found.insert((rel.clone(),a+i),expected.clone()).is_some() {
                duplicates.push(json!({"file":rel,"line":a+i}));
            }
        }
        cursor=cursor.saturating_add(b-a+1);
    }
    let mut results=Vec::new();
    for g in gold {
        let file=g["file"].as_str().unwrap();
        let a=g["start"].as_u64().unwrap() as usize;
        let b=g["end"].as_u64().unwrap() as usize;
        let source=&sources[file][a-1..b];
        assert_eq!(hash(&source.join("\n")),g["sourceSha256"].as_str().unwrap(),"actual gold body differs");
        let missing=(a..=b).filter(|n| !found.contains_key(&(file.to_owned(),*n))).collect::<Vec<_>>();
        results.push(json!({"file":file,"symbol":g["symbol"],"start":a,"end":b,"requiredLines":b-a+1,
            "exactLines":b-a+1-missing.len(),"missingLines":missing,
            "declarationIncluded":found.contains_key(&(file.to_owned(),a))}));
    }
    let original_needles=["fn run_turn_inner","fn run_tools_with_speculative","fn stream_chat(","fn execute_inner","fn handle_prompt("];
    json!({"exactBodies":results,"originalSignatureAssertions":original_needles.iter()
        .map(|n|json!({"needle":n,"present":out.text.contains(n)})).collect::<Vec<_>>(),
        "headers":headers,"unresolvedHeaders":unresolved,"nonVerbatimCoordinates":nonverbatim,
        "duplicateCoordinates":duplicates,"actualSourceCoordinates":found.len(),
        "fileCount":out.file_count,"blockCount":out.block_count,"packetBytes":out.text.len(),
        "packetSha256":hash(&out.text),"packet":out.text})
}
fn main() {
    let mut args=std::env::args().skip(1);
    let pins:Value=serde_json::from_str(&fs::read_to_string(args.next().unwrap()).unwrap()).unwrap();
    let label=args.next().unwrap();
    let mode=args.next().unwrap();
    assert!(args.next().is_none() && ["before","planner"].contains(&label.as_str()));
    let spec=&pins[&label];
    if mode=="original-test" {
        // This calls the original target function with its original assertions.
        // Catch expected panic so both pinned revisions can be recorded.
        let result=std::panic::catch_unwind(lyra_architecture_returns_implementations_from_whole_files_and_bulk_prefixes);
        let reason=result.as_ref().err().map(|e|e.downcast_ref::<String>().cloned().or_else(||e.downcast_ref::<&str>().map(|s|s.to_string())).unwrap_or_else(||"non-string panic".to_owned()));
        println!("{}",json!({"corpus":label,"commit":spec["commit"],"originalFixturePassed":result.is_ok(),"originalFixturePanic":reason}));
        return
    }
    assert_eq!(mode,"trace-replay");
    let dir=tempfile::tempdir().unwrap();
    let source=Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lyra");
    let dest=dir.path().join("src/lyra");
    fs::create_dir_all(&dest).unwrap();
    let paths=spec["corpus"].as_array().unwrap().iter().map(|f|{
        let file=f["path"].as_str().unwrap().strip_prefix("src-tauri/src/lyra/").unwrap();
        fs::copy(source.join(file),dest.join(file)).unwrap();
        format!("src/lyra/{file}")
    }).collect::<Vec<_>>();
    let root=dunce::canonicalize(dir.path()).unwrap();
    let sources=safe_sources(&root,&paths);
    let opened=Instant::now();
    let ws=Workspace::open(dir.path(),None,&[]).unwrap();
    let open_ms=elapsed(opened);
    let task="分析 Lyra 整体架构、入口、调度、provider 和工具调用的主链路";
    let started=Instant::now();
    let brief=ws.briefing(task,&[]);
    let briefing_ms=elapsed(started);
    assert!(brief.text.contains("run_turn_inner"),"original briefing assertion");
    for prefixes in [false,true] {
        let selections=paths.iter().map(|p| if prefixes {
            Selection{file:p.clone(),start:Some(1),end:Some(250),..Default::default()}
        }else{whole(p)}).collect::<Vec<_>>();
        eprintln!("{}",json!({"trace":"case_start","corpus":label,"prefixes":prefixes}));
        let t=Instant::now();
        let result=ws.assemble_focused(&selections,&[],&brief.evidence).unwrap();
        let assembly_ms=elapsed(t);
        println!("{}",json!({"corpus":label,"commit":spec["commit"],"prefixes":prefixes,"realModelRequests":0,
            "task":task,"selection":selections,"briefCandidates":brief.candidates,"briefRelated":brief.related,
            "briefPreflight":brief.preflight_selections,"brief":brief.text,
            "openMs":open_ms,"briefingMs":briefing_ms,"assemblyMs":assembly_ms,
            "coverage":coverage(&root,&sources,spec["gold"].as_array().unwrap(),&result)}));
        eprintln!("{}",json!({"trace":"case_end","corpus":label,"prefixes":prefixes}));
    }
}
