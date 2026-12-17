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
    files: BTreeMap<String, Vec<(usize,usize)>>,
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
fn relative(cwd: &Path, raw: &str) -> Option<String> {
    let path = Path::new(raw);
    let relative = if path.is_absolute() { path.strip_prefix(cwd).ok()? } else { path };
    let path = relative.to_str()?.replace('\\', "/");
    supported(&path).then_some(path)
}

fn manifest(cwd: &Path, text: &str) -> Ranges {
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

fn local(s: &Session, args: &Value) -> bool {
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
                for path in ranges.into_keys() {
                    if self.files.len() < MAX_FILES { self.files.entry(path).or_default(); }
                }
            }
            "read" => {
                let Some(path) = args["path"].as_str().and_then(|v| relative(&s.cwd,v)) else { return };
                let start = args["offset"].as_u64().unwrap_or(1) as usize;
                let n = args["limit"].as_u64().unwrap_or(2000).min(2000) as usize;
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

    pub(super) fn restored(&mut self, places: &[Place]) {
        for place in places { self.files.entry(place.path.clone()).or_default(); }
    }

    pub(super) fn finish(self, cwd: &Path, answer: &str) -> Vec<Place> {
        if self.changed || !self.recovered || self.files.is_empty() { return vec![]; }
        let words: BTreeSet<_> = IDENT.find_iter(answer).map(|m|m.as_str()).collect();
        let mut hits = vec![];
        scan(cwd, &self.files, |path, code, ranges| {
            let digest = hash(code);
            let named = answer.contains(path.rsplit('/').next().unwrap_or(path));
            for (index, line) in code.lines().enumerate() {
                let Some(cap) = DEF.captures(line) else { continue };
                let symbol = &cap[1];
                let cited = words.contains(symbol);
                let targeted = contains(ranges, index+1);
                if !cited || sensitive(symbol) { continue; }
                let score = 8 + 4 * targeted as usize + 3 * named as usize
                    + usize::from(symbol.contains('_')) + usize::from(symbol.len() >= 9);
                hits.push((score, Place { path:path.to_owned(), symbol:symbol.into(),
                    line:index+1, limit:54, digest:digest.clone() }));
            }
            // Tables, documents, logs and other plain text need no language
            // parser. Replay only the interval the native reader actually saw.
            for &(start,end) in ranges {
                if start == 0 || end < start { continue; }
                hits.push((3 + usize::from(named),Place {
                    path:path.to_owned(),symbol:String::new(),line:start,
                    limit:(end-start+1).min(160),digest:digest.clone()
                }));
            }
        });
        hits.sort_by_key(|(score,_)| std::cmp::Reverse(*score));
        let mut places: Vec<Place> = vec![];
        for (_,place) in hits {
            if places.iter().filter(|p|p.path == place.path).count() >= 4
                || places.iter().any(|p|p.path == place.path && p.line <= place.line
                    && place.line-p.line < p.limit.min(28)) { continue; }
            places.push(place);
            if places.len() >= MAX_PLACES { break; }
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
    let Ok(root) = dunce::canonicalize(cwd) else { return };
    let mut left = MAX_TOTAL;
    for (path,ranges) in files.iter().take(MAX_FILES) {
        if !supported(path) { continue; }
        let full = root.join(path);
        if dunce::canonicalize(&full).ok().as_ref() != Some(&full) { continue; }
        let Ok(meta) = fs::metadata(&full) else { continue };
        if !meta.is_file() || meta.len() > MAX_FILE.min(left) as u64 { continue; }
        let Ok(code) = fs::read_to_string(&full) else { continue };
        if code.len() > left { break; }
        left -= code.len();
        visit(path,&code,ranges);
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
            let mut n = 0usize;
            let mut bytes = 0;
            for row in lines[line..].iter().take(p.limit.min(160)) {
                let size = row.len()+12;
                if bytes+size > 5000 { break; }
                bytes += size;
                n += 1;
            }
            if n == 0 { continue; }
            let args = json!({"action":"call","tool":"read","args":{"path":path,"offset":line+1,"limit":n}});
            candidates.push((rank,bytes,p.digest != digest,args));
        }
    });
    // Apply the context budget in relevance order, not alphabetical filename order.
    candidates.sort_by_key(|r|r.0);
    let mut budget = 64 * 1024usize;
    let mut calls = vec![];
    let mut changed = 0;
    for (_,bytes,moved,args) in candidates {
        if bytes > budget { continue; }
        budget -= bytes;
        changed += usize::from(moved);
        calls.push(args);
    }
    let missing = places.len()-calls.len();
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
