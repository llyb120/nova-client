//! Remember successful evidence locations across tools, never a shell command,
//! provider answer, or source text. Only an exact task may prefetch code.
use super::*;
use serde::{Deserialize, Serialize};
use std::{fs, path::Path, sync::LazyLock};
use regex::Regex;

const MAX_FILES: usize = 24;
const MAX_FILE: usize = 1024 * 1024;
const MAX_TOTAL: usize = 10 * MAX_FILE;
const MAX_PLACES: usize = 20;

#[derive(Default)]
pub(super) struct Survey {
    changed: bool,
    recovered: bool,
    files: Ranges,
    search: Ranges,
    prior: Ranges,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Place {
    path: String,
    symbol: String,
    line: usize,
    limit: usize,
    digest: String,
}

type Ranges = BTreeMap<String, Vec<(usize,usize)>>;

static IDENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z_][A-Za-z_0-9]{3,79}").unwrap());
static DEF: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?m)^\s*(?:(?:pub(?:\([^)]*\))?|async|unsafe|export|default|public|private|static|abstract|internal|protected|open|final|override|const|inline)\s+)*(?:fn|struct|enum|trait|class|function|def|interface|func|fun|type|impl|record)\s+([A-Za-z_][A-Za-z_0-9]{3,79})\b"
).unwrap());

fn supported(path: &str) -> bool {
    !sensitive(path) && path.len() <= 240
        && path.split('/').all(|p| !p.is_empty() && !p.starts_with('.')
            && p.chars().all(|c|c.is_alphanumeric() || "_-. ".contains(c)))
        && matches!(path.rsplit('.').next(), Some("rs"|"ts"|"tsx"|"js"|"jsx"|"mjs"|"py"|"go"|"java"|"kt"|"cs"|"vue"
            |"md"|"mdx"|"txt"|"csv"|"tsv"|"json"|"jsonl"|"yaml"|"yml"|"toml"|"xml"|"log"|"html"|"sql"|"rst"))
}

// Normalize paths from native read as well as the current project's Polaris
// manifest. Never parse free-form prose or generated code as a file list.
pub(super) fn relative(cwd: &Path, raw: &str) -> Option<String> {
    let path = Path::new(raw);
    let relative = if path.is_absolute() { path.strip_prefix(cwd).ok()? } else { path };
    let path = relative.to_str()?.replace('\\', "/");
    supported(&path).then_some(path)
}

pub(super) fn manifest(cwd: &Path, text: &str) -> Ranges {
    let mut ranges = Ranges::new();
    let mut lines = text.lines();
    if !lines.by_ref().take(12).any(|l| l.starts_with("文件清单（")) { return ranges; }
    for line in lines.take(MAX_FILES) {
        let Some(row) = line.strip_prefix("- ") else { break };
        let Some((file, raw)) = row.split_once(": ") else { continue };
        let Some(path) = relative(cwd, file) else { continue };
        for range in raw.split(',').take(16) {
            let Some((a,b)) = range.trim().split_once('-') else { continue };
            if let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>()) {
                if a > 0 && b >= a { ranges.entry(path.clone()).or_default().push((a,b)); }
            }
        }
    }
    ranges
}

pub(super) fn allowed(s: &Session) -> bool {
    s.tools.iter().any(|tool| tool.name == "read")
}

pub(super) fn local(s: &Session, args: &Value) -> bool {
    if args.get("root").is_none() { return true; }
    let Some(root) = args["root"].as_str() else { return false };
    dunce::canonicalize(s.cwd.join(root)).is_ok_and(|p| Some(p) == dunce::canonicalize(&s.cwd).ok())
}

impl Survey {
    pub(super) fn failed(&mut self) { self.recovered = false; }

    pub(super) fn observe(&mut self, s: &Session, name: &str, args: &Value, result: &Value) {
        if !tool_succeeded(name, result) { self.failed(); return; }
        match name {
            "polaris" if allowed(s) && local(s,args) => {
                let ranges = manifest(&s.cwd, &text_content(&result["content"]));
                if ranges.is_empty() { return; }
                self.recovered = true;
                for (path, spans) in ranges {
                    if self.search.len() >= MAX_FILES && !self.search.contains_key(&path) { continue; }
                    let rows = self.search.entry(path).or_default();
                    rows.extend(spans.into_iter().take(16 - rows.len()));
                }
            }
            "read" => {
                let Some(path) = args["path"].as_str().and_then(|v| relative(&s.cwd,v)) else { return };
                let start = args["offset"].as_u64().unwrap_or(1) as usize;
                let text = text_content(&result["content"]);
                let n = text.lines().take(2000).enumerate().take_while(|(i,line)|
                    line.split_once('|').and_then(|(n,_)| n.parse::<usize>().ok())
                        == Some(start.saturating_add(*i))).count();
                self.range(path, start, n);
            }
            // Even when an auxiliary command succeeds we never parse, retain
            // or reissue it. Locations require a native read or search receipt.
            "bash" => self.recovered = true,
            _ => self.changed = true,
        }
    }

    fn range(&mut self, path: String, start: usize, n: usize) {
        if start == 0 || n == 0 || (self.files.len() >= MAX_FILES && !self.files.contains_key(&path)) { return; }
        self.recovered = true;
        let ranges = self.files.entry(path).or_default();
        if ranges.len() < 16 { ranges.push((start, start.saturating_add(n-1))); }
    }

    // Only successful host reads enter the prior set. They are context for
    // this turn, never votes for themselves or a new tool sequence.
    pub(super) fn prefetched(&mut self, args: &Value, result: &Value) {
        if !tool_succeeded("read", result) { return; }
        let (Some(path), Some(start), Some(n)) = (
            args["path"].as_str(), args["offset"].as_u64(), args["limit"].as_u64(),
        ) else { return };
        if start > 0 && n > 0 {
            self.prior.entry(path.into()).or_default()
                .push((start as usize, start.saturating_add(n-1) as usize));
        }
    }

    pub(super) fn finish(self, cwd: &Path, answer: &str) -> Vec<Place> {
        if self.changed || !self.recovered { return vec![]; }
        let words: BTreeSet<_> = IDENT.find_iter(answer).map(|m|m.as_str()).collect();
        let terms = crate::tool_experience::terms(answer);
        let mut rank_bytes = 1024 * 1024usize;
        let named = |path: &str| answer.contains(path.rsplit('/').next().unwrap_or(path));
        // Demand reads and cited files get first access to the scan budget,
        // even when an earlier search returned a full manifest.
        let mut files: Vec<_> = self.files.keys().chain(self.search.keys()).chain(self.prior.keys())
            .collect::<BTreeSet<_>>().into_iter().collect();
        files.sort_by_key(|p| (!self.files.contains_key(*p), !named(p), !self.search.contains_key(*p)));
        let mut hits = Vec::new();
        scan_paths(cwd, files, |path, code| {
            let direct = self.files.get(path).map(Vec::as_slice).unwrap_or_default();
            let search = self.search.get(path).map(Vec::as_slice).unwrap_or_default();
            let prior = self.prior.get(path).map(Vec::as_slice).unwrap_or_default();
            let digest = hash(code);
            let lines: Vec<_> = code.lines().collect();
            let mention = usize::from(named(path)) * 5;
            let mut symbols = Vec::new();
            for (index, line) in lines.iter().enumerate() {
                let Some(cap) = DEF.captures(line) else { continue };
                let symbol = &cap[1];
                if !words.contains(symbol) || sensitive(symbol) { continue; }
                let line = index + 1;
                let focus = if contains(direct, line) { 9 }
                    else if contains(search, line) { 4 }
                    else if contains(prior, line) { 2 }
                    else if !search.is_empty() && mention > 0 { 1 }
                    else { continue };
                let score = 7 + focus + mention + usize::from(symbol.contains('_'))
                    + usize::from(symbol.len() >= 9);
                symbols.push(line);
                hits.push((score, Place { path:path.into(), symbol:symbol.into(),
                    line, limit:54, digest:digest.clone() }));
                if symbols.len() >= 64 { break; }
            }
            // For unstructured material, prefer a passage echoed in the final
            // answer. Store offsets and a digest only, never the matched text.
            for (ranges, weight) in [(direct, 8), (prior, 2), (search, 1)] {
                for &(start,end) in ranges {
                    if start == 0 || start > lines.len() || end < start { continue; }
                    let end = end.min(lines.len());
                    if symbols.iter().any(|&n| start <= n && n <= end) { continue; }
                    if weight == 1 && (mention == 0 || !symbols.is_empty()) { continue; }
                    let mut best = (0, start);
                    for (i, row) in lines[start-1..end].iter().enumerate() {
                        if row.len() > 4096 || row.trim().is_empty() { continue; }
                        if row.len() > rank_bytes { break; }
                        rank_bytes -= row.len();
                        let matches = crate::tool_experience::terms(row)
                            .intersection(&terms).take(6).count();
                        if matches > best.0 { best = (matches, start+i); }
                        if best.0 == 6 { break; }
                    }
                    // One incidental word or number (for example a day of
                    // month) is not enough to keep an unrequested old passage.
                    if weight < 8 && mention == 0 && best.0 < 2 { continue; }
                    let line = if end - start < 64 { start } else { start.max(best.1.saturating_sub(12)) };
                    let score = weight + mention + best.0;
                    hits.push((score, Place {
                        path:path.into(), symbol:String::new(), line,
                        limit:(end-line+1).min(160), digest:digest.clone(),
                    }));
                }
            }
        });
        // Diminishing returns: a fourth snippet from one file must beat the
        // first useful snippet from a different file by a wide margin.
        let mut places: Vec<Place> = Vec::new();
        while places.len() < MAX_PLACES {
            let next = hits.iter().enumerate().filter_map(|(index,(score,p))| {
                let mut count = 0;
                for q in places.iter().filter(|q| q.path == p.path) {
                    if q.line == p.line || (p.symbol.is_empty() && q.line <= p.line
                        && p.line-q.line < q.limit.min(28)) { return None; }
                    count += 1;
                }
                (count < 4).then_some(((*score as isize) - 5*count, std::cmp::Reverse(index)))
            }).max();
            let Some((_,std::cmp::Reverse(index))) = next else { break };
            places.push(hits.remove(index).1);
        }
        places
    }
}

fn contains(ranges: &[(usize,usize)], line: usize) -> bool {
    ranges.iter().any(|&(a,b)| a <= line && line <= b)
}

// Scan only a bounded set of real source files. Do not follow a project link
// outside the working tree or trust a path loaded from the local book.
fn scan(cwd: &Path, files: &Ranges, mut visit: impl FnMut(&str,&str,&[(usize,usize)])) {
    scan_paths(cwd, files.keys(), |path,code| visit(path,code,&files[path]));
}

fn scan_paths<'a>(cwd: &Path, files: impl IntoIterator<Item=&'a String>, mut visit: impl FnMut(&str,&str)) {
    let Ok(root) = dunce::canonicalize(cwd) else { return };
    let mut left = MAX_TOTAL;
    for path in files.into_iter().take(MAX_FILES) {
        if !supported(path) { continue; }
        let full = root.join(path);
        if dunce::canonicalize(&full).ok().as_ref() != Some(&full) { continue; }
        let Ok(meta) = fs::metadata(&full) else { continue };
        if !meta.is_file() || meta.len() > MAX_FILE.min(left) as u64 { continue; }
        let Ok(code) = fs::read_to_string(&full) else { continue };
        if code.len() > left { break; }
        left -= code.len();
        visit(path,&code);
    }
}

// Re-resolve definitions in edited files. An old line number is never trusted
// after a change. Missing or ambiguous symbols require fresh investigation.
pub(super) fn plan(cwd: PathBuf, places: Vec<Place>) -> (Vec<Value>,usize,usize) {
    let files = places.iter().take(MAX_PLACES).map(|p|(p.path.clone(),vec![])).collect();
    let mut candidates = vec![];
    scan(&cwd,&files,|path,code,_| {
        let digest = hash(code);
        let lines: Vec<_> = code.lines().collect();
        for (rank,p) in places.iter().take(MAX_PLACES).enumerate().filter(|(_,p)|p.path==path) {
            let line = if p.symbol.is_empty() {
                let Some(line) = p.line.checked_sub(1).filter(|i|*i<lines.len()) else { continue };
                line
            } else if p.digest == digest {
                let Some(line) = p.line.checked_sub(1).filter(|i|*i < lines.len()) else { continue };
                if !DEF.captures(lines[line]).is_some_and(|m|&m[1] == p.symbol.as_str()) { continue; }
                line
            } else {
                let mut matches = lines.iter().enumerate().filter(|(_,line)|
                    DEF.captures(line).is_some_and(|m|&m[1] == p.symbol.as_str()));
                let Some((i,_)) = matches.next() else { continue };
                if matches.next().is_some() { continue; }
                i
            };
            let mut sizes = vec![];
            let mut bytes = 0;
            for row in lines[line..].iter().take(p.limit.min(160)) {
                let size = row.len()+12;
                if bytes+size > 5000 { break; }
                bytes += size;
                sizes.push(size);
            }
            if !sizes.is_empty() {
                candidates.push((rank, path.to_owned(), line+1, sizes, p.digest != digest));
            }
        }
    });
    // Budget unique rows *after* relocation, then join touching windows.
    // Adjacent symbols keep independent anchors for the next revision.
    candidates.sort_by_key(|r|r.0);
    let mut budget = 64 * 1024usize;
    let mut rows = BTreeMap::<String,BTreeMap<usize,(usize,bool)>>::new();
    let mut missing = places.len();
    for (rank,path,start,sizes,moved) in candidates {
        let file = rows.entry(path).or_default();
        let cost: usize = sizes.iter().enumerate().filter_map(|(i,n)|
            (!file.contains_key(&(start+i))).then_some(*n)).sum();
        if cost > budget { continue; }
        missing -= 1;
        budget -= cost;
        for i in 0..sizes.len() { file.entry(start+i).or_insert((rank,moved)); }
    }
    let mut spans: Vec<(usize,String,usize,usize,bool)> = Vec::new();
    for (path,file) in rows {
        for (line,(rank,moved)) in file {
            if let Some((prev,p,start,n,changed)) = spans.last_mut() {
                if *p == path && *start+*n == line {
                    *prev = (*prev).min(rank);
                    *n += 1;
                    *changed |= moved;
                    continue;
                }
            }
            spans.push((rank,path.clone(),line,1,moved));
        }
    }
    spans.sort_by_key(|s|s.0);
    let changed = spans.iter().filter(|s|s.4).count();
    let calls = spans.into_iter().map(|(_,path,start,n,_)|
        json!({"action":"call","tool":"read","args":{"path":path,"offset":start,"limit":n}})
    ).collect();
    (calls,changed,missing)
}

// Cold start: Polaris may show a caller and the top of a large file, but
// omit the called definition farther down. Fill a small number of those
// gaps in the same response. No extra model, process, or repository walk.
fn supplement(cwd: &Path, text: &str) -> (String,usize) {
    let files = manifest(cwd,text);
    if files.is_empty() { return Default::default(); }
    let mut refs = BTreeMap::<&str,usize>::new();
    for m in IDENT.find_iter(text) {
        let name = m.as_str();
        if name.len() >= 6 {
            let weight = if text[m.end()..].starts_with('(') { 4 } else { 1 };
            *refs.entry(name).or_default() += weight;
        }
    }
    let mut hits = vec![];
    scan(cwd,&files,|path,code,shown| {
        let lines: Vec<_> = code.lines().collect();
        let mut linked = BTreeSet::<String>::new();
        for (i,line) in lines.iter().enumerate() {
            if line.trim() == "#[cfg(test)]" && lines.get(i+1).is_some_and(|l|l.contains("mod tests")) { break; }
            if hits.len() >= 192 || contains(shown,i+1) { continue; }
            let Some(def) = DEF.captures(line) else { continue };
            let name = &def[1];
            let calls = refs.get(name).copied().unwrap_or_default();
            if (calls == 0 && !linked.contains(name)) || sensitive(name) || line.len() > 360 { continue; }
            let mut body = String::new();
            for (idx,row) in lines.iter().enumerate().skip(i).take(36) {
                if contains(shown,idx+1) || body.len()+row.len()+16 > 3000 { break; }
                body.push_str(&format!("{}|{}\n",idx+1,row));
                if idx > i && row.trim() == "}" && row.len() <= line.len()-line.trim_start().len()+1 { break; }
            }
            if body.is_empty() { continue; }
            if calls > 0 {
                for m in IDENT.find_iter(&body) {
                    if body[m.end()..].starts_with('(') && m.as_str().len() >= 6 {
                        linked.insert(m.as_str().to_owned());
                    }
                }
            }
            let score = calls.min(12) + 5 * usize::from(linked.contains(name) && calls == 0)
                + usize::from(name.contains('_'));
            hits.push((score,path.to_owned(),i+1,body));
        }
    });
    hits.sort_by_key(|(score, ..)| std::cmp::Reverse(*score));
    let mut out = String::new();
    let mut picked: Vec<(String,usize)> = vec![];
    for (_,file,at,body) in hits {
        if picked.iter().filter(|(p,_)|p==&file).count() >= 3
            || picked.iter().any(|(p,n)|p==&file && at.abs_diff(*n)<24) { continue; }
        if picked.len() >= 8 || out.len()+body.len()+file.len()+40 > 20*1024 { break; }
        out.push_str(&format!("\n## {file}:{at}\n{body}"));
        picked.push((file,at));
    }
    (out,picked.len())
}

pub(in crate::lyra::turn::flow) async fn enrich(s: &Session, args: &Value, out: &mut ToolOutcome) {
    if out.is_error || s.max_tool_rounds.is_some() || !allowed(s) || !local(s,args)
        || s.cancelled.load(Ordering::SeqCst) || !s.steer.lock().unwrap().is_empty() { return; }
    let text = text_content(&Value::Array(out.content.clone()));
    if text.len() > crate::lyra::prompt::POLARIS_OUTPUT_MAX_BYTES - 22*1024 { return; }
    let cwd = s.cwd.clone();
    let Ok((extra,count)) = tokio::task::spawn_blocking(move || supplement(&cwd,&text)).await else { return };
    if count == 0 || s.cancelled.load(Ordering::SeqCst) { return; }
    let note = format!("\n[Flow] 本轮已从上述项目文件补取 {count} 段被引用的定义片段。按行号核实，证据充分即回答，只同轮补读必要的缺口。\n{extra}");
    out.content.push(json!({"type":"text","text":note}));
    out.details.get_or_insert_with(||json!({}))["flowDefinitions"] = json!(count);
    crate::session_diagnostics::record_metric("flow_definitions",
        json!({"definitions":count,"bytes":extra.len()}));
}
