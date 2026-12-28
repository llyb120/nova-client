//! Test-only exact-source first-packet measurements. No external model/account.
use super::*;
use crate::nova_tools_native::context::explore::Briefing;
use serde::Deserialize;
use std::{collections::{BTreeMap, BTreeSet}, fs, path::PathBuf, process::Command};

#[derive(Deserialize)]
struct Gold {
    file: String, symbol: String, start: usize, end: usize,
    source: String, source_sha256: String,
    #[serde(default)] blob: String,
}

#[derive(Deserialize)]
struct Case {
    id: String, task: String, kind: String,
    #[serde(default)] files: BTreeMap<String, String>,
    #[serde(default)] explicit: Vec<String>,
    #[serde(default)] selection: Vec<Selection>,
    gold: Vec<Gold>,
    #[serde(default)] forbidden: Vec<Gold>,
    #[serde(default)] repo: String,
    #[serde(default)] commit: String,
    #[serde(default)] tree: String,
}
type Rows = BTreeMap<(String, usize), String>;

fn synthetic_cases() -> Vec<Case> {
    serde_json::from_str(include_str!("../../../../scripts/fixtures/polaris-ts-rust-matrix.json")).unwrap()
}
fn real_cases() -> Vec<Case> {
    serde_json::from_str(include_str!("../../../../scripts/fixtures/polaris-real-repositories.json")).unwrap()
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
    assert!(out.status.success(), "git {:?} failed: {}", args,
        String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().into()
}
fn real_root(case: &Case) -> PathBuf {
    let key = match case.repo.as_str() {
        "nova" => "NOVA_POLARIS_REAL_NOVA_ROOT",
        "vega" => "NOVA_POLARIS_REAL_VEGA_ROOT",
        _ => panic!("unknown fixture repository"),
    };
    let root = PathBuf::from(std::env::var(key).expect("set both pinned real checkout roots"));
    assert!(root.join(".git").exists(), "explicit root must be a Git checkout");
    let root = root.canonicalize().unwrap();
    assert_eq!(git(&root, &["rev-parse","HEAD"]), case.commit);
    assert_eq!(git(&root, &["rev-parse","HEAD^{tree}"]), case.tree);
    assert!(git(&root, &["status","--porcelain","--untracked-files=normal"]).is_empty(),
        "use an unmodified checkout of the pinned target, not the engine worktree");
    root
}
fn synthetic_root(case: &Case) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (file, source) in &case.files {
        let path = dir.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
    dir
}
fn expected(root: &Path, case: &Case, ranges: &[Gold]) -> Rows {
    let mut rows = Rows::new();
    for g in ranges {
        if !g.blob.is_empty() {
            assert_eq!(git(root, &["rev-parse", &format!("{}:{}",case.commit,g.file)]), g.blob);
        }
        let raw = fs::read_to_string(root.join(&g.file)).unwrap();
        let all = raw.lines().collect::<Vec<_>>();
        assert!(g.start > 0 && g.end <= all.len() && g.start <= g.end);
        let exact = all[g.start-1..g.end].join("\n");
        assert_eq!(exact, g.source, "stale fixture {}:{}",case.id,g.file);
        assert_eq!(sha(exact.as_bytes()),g.source_sha256);
        for (i,line) in all[g.start-1..g.end].iter().enumerate() {
            rows.insert((g.file.clone(),g.start+i),line.to_string());
        }
    }
    rows
}
fn choose(case: &Case, brief: &Briefing) -> Vec<Selection> {
    if case.kind == "fixed" { return case.selection.clone(); }
    brief.candidates.iter().filter(|s| case.gold.iter().any(|g|
        s.file==g.file && s.symbols.iter().any(|sym|sym==&g.symbol))).cloned().collect()
}
#[derive(Default)]
struct Seen { rows: Rows, duplicates: usize, source_rows: usize, files: BTreeSet<String> }
fn insert_row(seen:&mut Seen, path:&str, line:usize, body:&str) {
    seen.source_rows+=1;
    if seen.rows.insert((path.to_string(),line),body.to_string()).is_some() {seen.duplicates+=1;}
}
fn header(text:&str, paths:&BTreeSet<String>) -> Option<(String,usize,usize)> {
    let (path,range)=text.rsplit_once(':')?;
    let (a,b)=range.split_once('-')?;
    let (start,end)=(a.parse::<usize>().ok()?,b.parse::<usize>().ok()?);
    let p=path.replace('\\',"/");
    let matches=paths.iter().filter(|f| p==f.as_str() || p.ends_with(&format!("/{f}"))).collect::<Vec<_>>();
    if matches.len()!=1 || start==0 || start>end {return None;}
    Some((matches[0].clone(),start,end))
}
fn indexed_rows(packet:&str, paths:&BTreeSet<String>, compact:bool)->Seen {
    let mut seen=Seen::default();
    let mut current=None;
    for line in packet.lines() {
        if let Some(h)=line.strip_prefix("## ") {
            current=header(h,paths).map(|(f,s,e)| {seen.files.insert(f.clone());(f,s,e)});
            continue;
        }
        if let Some((f,n,end))=current.as_mut() {
            if *n>*end { current=None; continue; }
            if compact {
                if let Some((num,body))=line.split_once('|') {
                    if let Ok(i)=num.parse::<usize>() {
                        if i>=*n && i<=*end {insert_row(&mut seen,f,i,body);}
                    }
                }
            } else {
                insert_row(&mut seen,f,*n,line);*n+=1;
            }
        }
    }
    seen
}
fn correct(rows:&Rows,key:&(String,usize),value:&str)->bool {
    rows.get(key).is_some_and(|body|body==value)
}
fn missing_ranges(expected:&Rows,seen:&Rows)->Vec<ReadSlice> {
    let mut ranges:Vec<ReadSlice>=Vec::new();
    for ((file,num),value) in expected.iter().filter(|(k,v)|!correct(seen,k,v)) {
        if let Some(last)=ranges.last_mut() {
            if &last.file==file && last.end==Some(*num-1) {
                last.end=Some(*num);continue;
            }
        }
        ranges.push(ReadSlice{file:file.clone(),start:Some(*num),end:Some(*num)});
    }
    ranges
}
fn read_receipts(packet:&str, paths:&BTreeSet<String>, seen:&mut Rows)->usize {
    let mut current:Option<(String,usize,usize)>=None;
    let mut receipts=0;
    for line in packet.lines() {
        if let Some(h)=line.strip_prefix("READ ") {
            current=h.split_once(" (").and_then(|(h,_)|header(h,paths));
            if current.is_some(){receipts+=1;}
            continue;
        }
        if let (Some((f,s,e)),Some((num,body)))=(&current,line.split_once("| ")) {
            if let Ok(i)=num.parse::<usize>() {
                if i>=*s && i<=*e {seen.insert((f.clone(),i),body.to_string());}
            }
        }
    }
    receipts
}
fn report_packet(case:&Case, root:&Path, ws:&Workspace, packet:&str, compact:bool,
    selected:usize, selector_requests:usize, open_ms:u128, briefing_ms:u128,
    delivery_ms:u128, assembly_error:Option<String>, file_count:Option<usize>) -> bool {
    let gold=expected(root,case,&case.gold);
    let forbidden=expected(root,case,&case.forbidden);
    assert!(!gold.is_empty());
    assert!(!gold.keys().any(|k|forbidden.contains_key(k)));
    let paths=gold.keys().chain(forbidden.keys()).map(|(f,_)|f.clone()).collect::<BTreeSet<_>>();
    let seen=indexed_rows(packet,&paths,compact);
    let first=gold.iter().filter(|(k,v)|correct(&seen.rows,k,v)).count();
    let wrong=forbidden.iter().filter(|(k,v)|correct(&seen.rows,k,v)).count();
    let missing=missing_ranges(&gold,&seen.rows);
    // Oracle-directed supplemental reads are real host operations, NOT model
    // rounds. Same exact missing ranges, same batch cap, no invented receipts.
    let started=Instant::now();
    let mut after=seen.rows;
    let mut receipts=0;
    for chunk in missing.chunks(8) {
        let result=ws.execute_batch(&BatchRequest{read:chunk.to_vec(),..Default::default()},false);
        receipts+=read_receipts(&result,&paths,&mut after);
    }
    let recovered=gold.iter().filter(|(k,v)|correct(&after,k,v)).count();
    let row=json!({
        "id":case.id, "repo":case.repo, "kind":case.kind, "compact":compact,
        "selected":selected,"gold_lines":gold.len(),"first_exact_lines":first,
        "missing_ranges":missing,"forbidden_exact_lines":wrong,"duplicate_tracked_lines":seen.duplicates,
        "packet_bytes":packet.len(),"tracked_files":seen.files.len(),"tracked_source_rows":seen.source_rows,
        "assembled_file_count":file_count, "assembly_error":assembly_error,
        "selector_http_requests":selector_requests,"host_read_slices_requested":missing.len(),
        "host_read_receipts":receipts,"host_read_batches":(missing.len()+7)/8,
        "after_host_reads_exact_lines":recovered,"open_ms":open_ms,"briefing_ms":briefing_ms,
        "delivery_ms":delivery_ms,"supplement_host_ms":started.elapsed().as_millis()
    });
    eprintln!("POLARIS_MATRIX {}",row);
    assembly_error.is_none() && first==gold.len() && wrong==0 && seen.duplicates==0
        && packet.len()<=if compact {10*1024}else{220*1024}
}
fn first_packet(case:&Case, root:&Path, compact:bool)->bool {
    let start=Instant::now();
    let ws=Workspace::open(root,None,&case.explicit).unwrap();
    let open_ms=start.elapsed().as_millis();
    let start=Instant::now();
    let brief=ws.briefing(&case.task,&[]);
    let selected=choose(case,&brief);
    let briefing_ms=start.elapsed().as_millis();
    let start=Instant::now();
    let result=if compact {
        ws.assemble_compact(&selected,&[],CompactAssembleOptions {
            task:&case.task,max_total_bytes:9*1024,want_tests:false
        })
    }else{ws.assemble_focused(&selected,&[],&brief.evidence)};
    let delivery_ms=start.elapsed().as_millis();
    let (packet,files,error)=match result {Ok(a)=>(a.text,a.file_count,None),Err(e)=>(String::new(),0,Some(e))};
    report_packet(case,root,&ws,&packet,compact,selected.len(),0,open_ms,briefing_ms,
        delivery_ms,error,Some(files)) && (!compact || packet.len()<=9*1024)
}
async fn one_selector(case:&Case, root:&Path, compact:bool)->bool {
    use crate::lyra::turn::tests::{capturing_server,text_reply};
    let ws=Workspace::open(root,None,&case.explicit).unwrap();
    let selected=choose(case,&ws.briefing(&case.task,&[]));
    let answer=json!({"select":&selected,"done":true}).to_string();
    let (url,bodies)=capturing_server(vec![text_reply(&answer)]).await;
    let config=json!({"provider":{"p":{"api":"openai-completions","options":{"baseURL":url},
        "models":{"m":{"reasoning":true,"options":{"supportsThinkingToggle":false,"reasoning_effort":"none"}}}}}});
    let model=crate::lyra::config::resolve_model(&config,Some("p/m"),&HashMap::new()).unwrap();
    let http=reqwest::Client::builder().no_proxy().build().unwrap();
    let args=json!({"task":&case.task,"files":&case.explicit});
    let start=Instant::now();
    let result=run_with_delivery(root,&args,&model,&http,&Arc::new(AtomicBool::new(false)),compact).await;
    let elapsed=start.elapsed().as_millis();
    let requests=bodies.lock().unwrap().len();
    let (packet,error)=match result {Ok(s)=>(s,None),Err(e)=>(String::new(),Some(e))};
    report_packet(case,root,&ws,&packet,compact,selected.len(),requests,0,0,elapsed,error,None)
        && requests==1 && packet.contains("模型请求=1")
}

#[test]
#[ignore="comparison diagnostic; run explicitly against both engine revisions"]
fn ts_rust_matrix_first_packet_diagnostics() {
    let mut failures=vec![];
    for case in synthetic_cases() {
        let dir=synthetic_root(&case);
        for compact in [false,true] {
            if !first_packet(&case,dir.path(),compact) {failures.push(format!("{} compact={compact}",case.id));}
        }
    }
    assert!(failures.is_empty(),"first-packet gaps: {:?}",failures);
}

#[test]
fn ts_rust_matrix_named_unknown_and_root_budget_controls() {
    let cases=synthetic_cases();
    for case in cases.iter().filter(|c|c.kind=="offered") {
        let dir=synthetic_root(case);
        let ws=Workspace::open(dir.path(),None,&case.explicit).unwrap();
        let broad=ws.briefing(&format!("梳理 {}",case.explicit[0]),&[]);
        assert!(broad.candidates.len()<=6,"broad cap escaped: {}",case.id);
        let unknown=ws.briefing(&format!("{}、`missingRequestedDefinition`",&case.task),&[]);
        assert!(unknown.candidates.len()<=6,"unknown target overflow: {}",case.id);
        let brief=ws.briefing(&case.task,&[]);
        let result=ws.assemble_compact(&choose(case,&brief),&[],CompactAssembleOptions{
            task:&case.task,max_total_bytes:512,want_tests:false
        }).unwrap();
        assert!(result.text.len()<=512,"tiny budget escaped: {}",case.id);
    }
    let root=tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("allowed")).unwrap();
    fs::write(root.path().join("allowed/wanted.rs"),"fn f() { let v = 1729; }\n").unwrap();
    fs::write(root.path().join("outside.rs"),"fn f() { let v = 9999; }\n").unwrap();
    let ws=Workspace::open(&root.path().join("allowed"),None,&["wanted.rs".into()]).unwrap();
    let forbidden=ws.execute_batch(&BatchRequest{read:vec![ReadSlice{
        file:"../outside.rs".into(),start:Some(1),end:Some(1)
    }],..Default::default()},false);
    assert!(!forbidden.contains("9999"),"outside-root source appeared");
}

#[tokio::test]
#[ignore="comparison diagnostic; run explicitly against both engine revisions"]
async fn ts_rust_matrix_one_actual_local_selector() {
    let mut failures=vec![];
    for case in synthetic_cases().into_iter().filter(|c|matches!(c.id.as_str(),
        "ts_overlap_prefix"|"rust_overlap_prefix"|"tsx_named_reexport")) {
        let dir=synthetic_root(&case);
        for compact in [false,true] {
            if !one_selector(&case,dir.path(),compact).await {failures.push(format!("{} compact={compact}",case.id));}
        }
    }
    assert!(failures.is_empty(),"local selector first-packet gaps: {:?}",failures);
}

#[test]
#[ignore="require explicit clean pinned public Nova and Vega checkout roots"]
fn ts_rust_matrix_real_repositories() {
    let mut failures=vec![];
    for case in real_cases() {
        let root=real_root(&case);
        for compact in [false,true] {
            if !first_packet(&case,&root,compact) {failures.push(format!("{} compact={compact}",case.id));}
        }
    }
    assert!(failures.is_empty(),"real repository first-packet gaps: {:?}",failures);
}

#[tokio::test]
#[ignore="require explicit clean pinned public Nova and Vega checkout roots"]
async fn ts_rust_matrix_real_repositories_one_selector() {
    let mut failures=vec![];
    for case in real_cases().into_iter().filter(|c|c.kind=="fixed") {
        let root=real_root(&case);
        for compact in [false,true] {
            if !one_selector(&case,&root,compact).await {failures.push(format!("{} compact={compact}",case.id));}
        }
    }
    assert!(failures.is_empty(),"real repository local selector gaps: {:?}",failures);
}

// Guard the scorer itself: names in a summary, wrong source at a valid path,
// unnumbered snippets, clipped lines and unrelated source are not receipts.
#[test]
fn ts_rust_matrix_scorer_counts_only_exact_path_line_and_source() {
    let paths=BTreeSet::from(["src/dep.rs".to_string(),"other/dep.rs".to_string()]);
    let gold=Rows::from([(("src/dep.rs".into(),2),"    1729".into()),
        (("src/dep.rs".into(),3),"}".into())]);
    let packet="1729\n## other/dep.rs:2-2\n2|    1729\n## src/dep.rs:2-3\n2|    1729...\n3|}";
    let seen=indexed_rows(packet,&paths,true);
    assert_eq!(gold.iter().filter(|(k,v)|correct(&seen.rows,k,v)).count(),1);
    let mut received=seen.rows;
    assert_eq!(read_receipts("READ src/dep.rs:2-2 (共 3L):\n2|     1729\n",&paths,&mut received),1);
    assert_eq!(gold.iter().filter(|(k,v)|correct(&received,k,v)).count(),2);
    let focused=indexed_rows("## /repo/src/dep.rs:2-3\n    1729\n}\n",&paths,false);
    assert_eq!(gold.iter().filter(|(k,v)|correct(&focused.rows,k,v)).count(),2);
    let duplicate=indexed_rows("## src/dep.rs:2-2\n2|    1729\n## src/dep.rs:2-2\n2|    1729",&paths,true);
    assert_eq!(duplicate.duplicates,1);
}
