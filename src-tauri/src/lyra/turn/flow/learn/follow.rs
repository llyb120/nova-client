//! Bind fresh tool receipts to a fixed read-only script. No model-written
//! control flow, replayed command, or source text from an earlier task.
use super::*;
use std::path::Path;

const MAX_FILES: usize = 4;
const MAX_ITEMS: usize = 12;
const MAX_BATCHES: usize = 8;
const MAX_WINDOWS: usize = 3;
const MAX_FILE: u64 = 256 * 1024;
const COLLECT: &str = r#"
const {path,offset,limit,line,anchor}=item;
const r=await call('read',{path,offset,limit});
if(!r.ok)return decide('读取失败，是否需要其他证据？',{path,line});
const rows=[];
for(const s of r.text.split('\n').slice(0,limit)){
  if(!s.startsWith((offset+rows.length)+'|'))break;
  rows.push(s.replace(/\r$/,''));
}
const i=line-offset;
if(!rows.length || (line && (!rows[i] || (anchor!=null && rows[i]!==line+'|'+anchor))))
  return decide('定位已变化，是否需要重新检索？',{path,line});
if(!line && rows.length!==limit)return decide('尾页已变化，是否需要重新读取？',{path});
const text=rows.join('\n');
if(text.length<=3600)return {path,text};
if(!line)return decide('尾页过大，是否需要分段？',{path});
return {path,text:rows.slice(Math.max(0,i-3),i+4).join('\n').slice(0,3600),partial:true};"#;

type Spans = BTreeMap<String, Vec<(usize, usize)>>;
type Hits = BTreeMap<String, Vec<(usize, Option<String>)>>;

#[derive(Default)]
pub(in crate::lyra::turn::flow) struct Follow {
    pub(super) allow_search: bool,
    pending: Vec<Value>,
    seen: Spans,
    links: links::Links,
    requested: Spans,
    prefetch: BTreeMap<(String, usize), String>,
    queued: Vec<Value>,
    dispatched: usize,
    batches: usize,
    // Learn a dependency, not a prompt or a file. A confirmed manual
    // read can unlock the same small fan-out on a different live search.
    pub(super) learned: bool,
    confirmed: bool,
    // A complete native sequence can prove the map without any automatic
    // execution. Partial or single bounded reads must not widen scope.
    manual_map: bool,
    verifying: BTreeSet<String>,
    replay: bool,
    automatic: BTreeSet<String>,
    repeated: BTreeSet<String>,
    partial: bool,
}

fn local(root: &Path, item: &mut Value) -> Option<()> {
    let path = item["path"].as_str()?;
    let file = root.join(path);
    if dunce::canonicalize(&file).ok().as_ref() != Some(&file) {
        return None;
    }
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !(1..=MAX_FILE).contains(&meta.len()) {
        return None;
    }
    // Several distant matches in a small document fit more cheaply in
    // one read than multiple overlapping windows plus another model turn.
    if item["cluster"] == true && meta.len() <= 3328 && item["line"].as_u64()? <= 160 {
        item["offset"] = json!(1);
        item["limit"] = json!(160);
    }
    Some(())
}

fn covered(seen: &Spans, path: &str, line: usize) -> bool {
    seen.get(path)
        .is_some_and(|ranges| ranges.iter().any(|&(a, b)| (a..=b).contains(&line)))
}

// Only bind a line that can be checked verbatim against a native read.
// rg omits the filename when the sole operand is a single file.
pub(super) fn hit(
    cwd: &Path,
    roots: &[String],
    row: &str,
    highlighted: bool,
) -> Option<(String, usize, String)> {
    let (head, rest) = row.split_once(':')?;
    let (raw, n, body) = if let Ok(n) = head.parse::<usize>() {
        let [file] = roots else {
            return None;
        };
        (file.as_str(), n, rest)
    } else {
        let (number, body) = rest.split_once(':')?;
        let path = head
            .strip_prefix("./")
            .or_else(|| head.strip_prefix(".\\"))
            .unwrap_or(head);
        (path, number.parse().ok()?, body)
    };
    let path = source::relative(cwd, raw)?;
    // Select-String decorates matches in its display stream. Match only
    // paired reverse-video markers in the body, never rewrite the path,
    // search receipt or source. Other escapes still require exact proof.
    static MARK: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\x1b\[7m([^\x1b]*)\x1b\[0m").unwrap());
    let plain;
    let body = if highlighted && body.contains('\x1b') {
        plain = MARK.replace_all(body, "$1");
        plain.as_ref()
    } else {
        body
    };
    if !(1..=1_000_000).contains(&n)
        || body.len() > 400
        || body.trim().is_empty()
        || sensitive(body)
        || !roots
            .iter()
            .any(|r| r.is_empty() || Path::new(&path).starts_with(r))
    {
        return None;
    }
    Some((path, n, body.to_owned()))
}

// A compiler, linter or validator may report file:line:column on failure.
// Diagnostics have no source anchor, so they may only fill a gap in a file
// the model itself already opened. Never treat a log as a new file list.
fn diagnostic(cwd: &Path, row: &str) -> Option<(String, usize)> {
    static LOCATION: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"^(?:\x1b\[[0-9;]*m)*\s*(?:--> )?(?:\.[/\\])?([^:]+):([0-9]{1,6}):[0-9]{1,6}(?::|\s|$)",
        )
        .unwrap()
    });
    let cap = LOCATION.captures(row)?;
    let path = source::relative(cwd, &cap[1])?;
    let line = cap[2].parse().ok()?;
    (line > 0).then_some((path, line))
}

// Explicit ranges are hard bounds. A normal read can finish a short tail
// after the reader's 2000-line page, but never open a different file.
fn tail(path: &str, args: &Value, text: &str) -> Option<Value> {
    if args.as_object()?.len() != 1 {
        return None;
    }
    let (body, note) = text.rsplit_once("\n\n[Showing lines 1-2000 of ")?;
    let total = note
        .strip_suffix(". Use offset=2001 to continue.]")?
        .parse::<usize>()
        .ok()?;
    if !(2001..=2128).contains(&total)
        || body.lines().count() != 2000
        || !body.lines().enumerate().all(|(i, line)| {
            line.split_once('|')
                .is_some_and(|(n, _)| n.parse::<usize>() == Ok(i + 1))
        })
    {
        return None;
    }
    Some(json!({"path":path,"offset":2001,"limit":total-2000}))
}

impl Follow {
    pub(super) fn open(input: &Value) -> Option<Box<Self>> {
        let text = text_content(&input["content"]);
        if text.trim().is_empty() || text.len() > 8192 || sensitive(&text) {
            return None;
        }
        let lower = text.to_ascii_lowercase();
        let scoped = Task::paths().is_match(&text)
            || [
                "只查",
                "只搜",
                "只看",
                "只列",
                "不打开",
                "别打开",
                "仅",
                "不要读",
                "别读",
                "不读取",
                "不要打开",
                "禁止",
                "不看",
                "only ",
                "do not read",
                "don't read",
                "no reads",
                "do not open",
                "don't open",
            ]
            .iter()
            .any(|word| lower.contains(word));
        Some(Box::new(Self {
            allow_search: !scoped,
            ..Self::default()
        }))
    }

    pub(in crate::lyra::turn::flow) fn interrupt(&mut self) {
        self.pending.clear();
        self.queued.clear();
        self.seen.clear();
        self.links = links::Links::default();
        self.requested.clear();
        self.prefetch.clear();
        self.confirmed = false;
        self.manual_map = false;
        self.verifying.clear();
        self.learned = false;
    }

    pub(super) fn feedback(&self) -> Option<bool> {
        if !self.allow_search {
            return None;
        }
        if self.automatic.is_empty() {
            return (self.manual_map && !self.partial).then_some(true);
        }
        if self.partial || self.repeated.len() * 2 >= self.automatic.len() {
            return Some(false);
        }
        (self.confirmed || self.manual_map).then_some(true)
    }

    fn observe_read(
        &mut self,
        cwd: &Path,
        args: &Value,
        result: &Value,
        pending: &[Value],
    ) -> bool {
        let Some(path) = args["path"].as_str().and_then(|p| source::relative(cwd, p)) else {
            return false;
        };
        let text = evidence_text(&result["content"]);
        let start = args["offset"].as_u64().unwrap_or(1) as usize;
        let count = text
            .lines()
            .take(2000)
            .enumerate()
            .take_while(|(i, l)| {
                l.split_once('|').and_then(|(n, _)| n.parse::<usize>().ok())
                    == Some(start.saturating_add(*i))
            })
            .count();
        if start == 0 || count == 0 || self.seen.len() >= 128 {
            return false;
        }
        self.links.remember(&text);
        if self.automatic.contains(&path)
            && self.requested.get(&path).is_some_and(|windows| {
                windows
                    .iter()
                    .any(|&(a, b)| a < start.saturating_add(count) && b >= start)
            })
        {
            self.repeated.insert(path.clone());
        }
        let spans = self.seen.entry(path.clone()).or_default();
        if spans.len() < 32 {
            spans.push((start, start.saturating_add(count - 1)));
        }
        if spans.len() == 1 {
            if let Some(item) = tail(&path, args, &text) {
                self.queued.push(item);
            }
        }
        pending.iter().any(|item| {
            if item["path"] != path {
                return false;
            }
            let Some(anchor) = item["anchor"].as_str() else {
                return false;
            };
            let exact = format!("{}|{anchor}", item["line"]);
            text.lines().take(count).any(|l| l == exact)
        })
    }

    // A prefetch can suppress duplicate work, but cannot authorize
    // further discovery or count as a manual confirmation for Learn.
    pub(super) fn prefetched(&mut self, cwd: &Path, args: &Value, result: &Value) {
        let Some(path) = args["path"].as_str().and_then(|p| source::relative(cwd, p)) else {
            return;
        };
        let start = args["offset"].as_u64().unwrap_or(1) as usize;
        for (i, row) in evidence_text(&result["content"])
            .lines()
            .take(2000)
            .enumerate()
        {
            let Some((n, body)) = row.split_once('|') else {
                break;
            };
            let line = start.saturating_add(i);
            if n.parse::<usize>() != Ok(line) || self.prefetch.len() >= 2048 {
                break;
            }
            self.prefetch.insert((path.clone(), line), hash(body));
        }
    }

    fn collect(&self, hits: &mut Hits, cwd: &Path, ps: bool, cmd: &str, text: &str) {
        if ps {
            if let Some(specs) = powershell::inventory(cmd) {
                // A bounded tracked-file set must include a file already
                // opened. Never interpret unframed git status as a list.
                let Some(paths) = text
                    .lines()
                    .take(MAX_FILES + 1)
                    .map(|line| source::relative(cwd, line))
                    .collect::<Option<Vec<_>>>()
                else {
                    return;
                };
                if paths.len() <= MAX_FILES
                    && paths.iter().any(|p| self.seen.contains_key(p))
                    && paths.iter().all(|p| {
                        specs.iter().any(|s| {
                            s.strip_suffix('*').map_or(p == *s, |stem| {
                                p.strip_prefix(stem).is_some_and(|rest| !rest.contains('/'))
                            })
                        })
                    })
                {
                    for path in paths {
                        if !self.seen.contains_key(&path) && !self.requested.contains_key(&path) {
                            hits.entry(path).or_insert_with(|| vec![(1, None)]);
                        }
                    }
                }
                return;
            }
        }
        let args = json!({"command":cmd});
        let Some(roots) = search::numbered_roots(&args, ps, cwd) else {
            return;
        };
        let highlighted = ps && cmd.contains("Select-String -Pattern ");
        let rows: Vec<_> = text
            .lines()
            .take(120)
            .filter_map(|line| hit(cwd, &roots, line, highlighted))
            .collect();
        let count = rows.iter().map(|r| &r.0).collect::<BTreeSet<_>>().len();
        let focused = if count > MAX_FILES {
            let keys = search::pattern(&args, ps, cwd).unwrap_or_default();
            let mut files = self.links.focus(keys, &rows, &self.seen);
            files.retain(|p| {
                rows.iter().any(|(path, n, _)| {
                    p == path
                        && !covered(&self.seen, path, *n)
                        && !covered(&self.requested, path, *n)
                })
            });
            let accepted = (1..=MAX_FILES).contains(&files.len());
            monitor::metric(
                "flow_trace",
                json!({
                    "stage":if accepted {"focus"} else {"skip"},"reason":"broad",
                    "files":count,"linked":files.len()
                }),
            );
            if !accepted {
                return;
            }
            Some(files)
        } else {
            None
        };
        for (path, n, anchor) in rows {
            if self
                .prefetch
                .get(&(path.clone(), n))
                .is_some_and(|digest| *digest == hash(&anchor))
            {
                continue;
            }
            if focused.as_ref().is_some_and(|files| !files.contains(&path)) {
                continue;
            }
            if !covered(&self.seen, &path, n) && !covered(&self.requested, &path, n) {
                hits.entry(path).or_default().push((n, Some(anchor)));
            }
        }
    }

    fn content(&mut self, cwd: &Path, cmd: &str, body: &str, pending: &[Value]) -> bool {
        if !search::CONTENT.is_match(cmd) {
            return false;
        }
        let mut fields = cmd.split('|').next().unwrap().split_whitespace().skip(1);
        let Some(raw) = fields.find(|w| !w.starts_with('-')) else {
            return false;
        };
        let Some(path) = source::relative(cwd, raw) else {
            return false;
        };
        let mut skip = 0;
        let mut flags = cmd.split_whitespace();
        while let Some(flag) = flags.next() {
            if flag.eq_ignore_ascii_case("-skip") {
                let Some(n) = flags
                    .next()
                    .and_then(|w| w.parse::<usize>().ok())
                    .filter(|n| *n < 1_000_000)
                else {
                    return false;
                };
                skip = n;
            }
        }
        let mut args = json!({"path":path});
        if cmd.contains('|') || cmd.to_ascii_lowercase().contains(" -totalcount ") {
            args["offset"] = json!(skip + 1);
        }
        let numbered = body
            .lines()
            .take(2000)
            .enumerate()
            .map(|(i, l)| format!("{}|{}", skip + i + 1, l))
            .collect::<Vec<_>>()
            .join("\n");
        self.observe_read(
            cwd,
            &args,
            &json!({"content":[{"type":"text","text":numbered}]}),
            pending,
        ) && args.get("offset").is_none()
    }

    pub(super) fn observe(&mut self, s: &Session, calls: &[Call], results: &[Value]) {
        let pending = std::mem::take(&mut self.pending);
        let mut verifying = std::mem::take(&mut self.verifying);
        self.queued.clear();
        self.replay = false;
        if !source::allowed(s)
            || results
                .iter()
                .any(|r| r["details"]["jobId"].is_u64() && r["details"]["exitCode"].is_null())
            || !ready(s)
            || calls.iter().any(|(id, _, _)| id.starts_with("learn_"))
        {
            return;
        }
        if calls
            .iter()
            .any(|(_, name, _)| !matches!(name.as_str(), "read" | "bash" | "polaris"))
        {
            self.interrupt();
            return;
        }
        let mut matched = false;
        let prior = verifying.len();
        for ((_, name, args), result) in calls.iter().zip(results) {
            if name == "read"
                && tool_succeeded(name, result)
                && self.observe_read(&s.cwd, args, result, &pending)
            {
                matched |= prior == 0 && args.as_object().is_some_and(|a| a.len() == 1);
                if let Some(path) = args["path"]
                    .as_str()
                    .and_then(|p| source::relative(&s.cwd, p))
                {
                    verifying.insert(path);
                }
            }
        }
        // A serial model may consume the map one bounded read at a time.
        // Carry it only across consecutive, distinct, verified reads. No
        // automatic expansion from a partial selection or a later batch.
        if !calls.is_empty()
            && verifying.len() == prior + calls.len()
            && calls.len() == results.len()
        {
            if pending
                .iter()
                .all(|v| v["path"].as_str().is_some_and(|p| verifying.contains(p)))
            {
                self.manual_map |= verifying.len() >= 2;
            } else if !matched {
                self.verifying = verifying;
                self.pending = pending.clone();
            }
        }
        if self.dispatched >= MAX_ITEMS || self.batches >= MAX_BATCHES {
            self.queued.clear();
            return;
        }
        let mut hits = Hits::new();
        let ps = s
            .shell
            .as_ref()
            .is_some_and(|sh| sh.kind == crate::lyra::prompt::ShellKind::PowerShell);
        for ((_, name, args), result) in calls.iter().zip(results) {
            if name != "bash" {
                continue;
            }
            if !self.allow_search {
                self.queued.clear();
                return;
            }
            if result["details"]["flowSkipped"] == true {
                continue;
            }
            if ps {
                if let Some(parts) = powershell::sections(args, result) {
                    for &(cmd, body) in &parts {
                        matched |= self.content(&s.cwd, cmd, body, &pending);
                    }
                    for (cmd, body) in parts {
                        self.collect(&mut hits, &s.cwd, ps, cmd, body);
                    }
                    continue;
                }
            }
            if !tool_succeeded(name, result) {
                if result["details"]["exitCode"]
                    .as_i64()
                    .is_some_and(|code| code != 0)
                {
                    for row in evidence_text(&result["content"]).lines().take(60) {
                        if let Some((path, n)) = diagnostic(&s.cwd, row) {
                            if self.seen.contains_key(&path)
                                && !covered(&self.seen, &path, n)
                                && !covered(&self.requested, &path, n)
                            {
                                hits.entry(path).or_default().push((n, None));
                            }
                        }
                    }
                }
                continue;
            }
            if !search::observation(args, ps, &s.cwd) {
                // A possible mutation invalidates earlier speculative work.
                // A later, separately checked search still has fresh evidence.
                hits.clear();
                self.queued.clear();
                matched = false;
                continue;
            }
            let cmd = args["command"].as_str().unwrap_or_default();
            let text = evidence_text(&result["content"]);
            if ps && result["details"].get("originalBytes").is_none() {
                matched |= self.content(&s.cwd, cmd, &text, &pending);
            }
            self.collect(&mut hits, &s.cwd, ps, cmd, &text);
        }
        if prior == 0
            && matched
            && calls.iter().zip(results).all(|((_, name, args), r)| {
                tool_succeeded(name, r)
                    && (name == "read" || (name == "bash" && search::observation(args, ps, &s.cwd)))
            })
        {
            self.confirmed = true;
            self.queued.extend(pending.into_iter().filter(|v| {
                v["path"]
                    .as_str()
                    .is_some_and(|p| !self.seen.contains_key(p))
            }));
        }
        hits.retain(|path, rows| {
            rows.retain(|(n, _)| !covered(&self.seen, path, *n));
            !rows.is_empty() && !self.queued.iter().any(|v| v["path"] == *path)
        });
        if hits.len() > MAX_FILES {
            hits.retain(|path, _| self.seen.contains_key(path));
            if hits.len() > MAX_FILES {
                hits.clear();
            }
        }
        let mut ranked: Vec<_> = hits.into_iter().collect();
        ranked.sort_by_key(|(_, rows)| std::cmp::Reverse(rows.len()));
        // One unambiguous target, an active read sequence or a learned
        // dependency can be bound immediately. Otherwise wait one batch
        // for a real native read to verify the relationship.
        let opening = self.seen.is_empty();
        self.replay =
            opening && self.learned && !self.partial && (2..=MAX_FILES).contains(&ranked.len());
        let wait = opening && ranked.len() > 1 && !self.replay;
        // Fair first pass across files, then fill distant gaps in the
        // same script. Never use an adjacent line as another search hit.
        let dest = if wait {
            &mut self.pending
        } else {
            &mut self.queued
        };
        let mut extra = Vec::new();
        for (path, mut rows) in ranked.into_iter().take(MAX_FILES) {
            rows.sort_by_key(|row| row.0);
            let cluster = !self.seen.contains_key(&path)
                && !self.requested.contains_key(&path)
                && (self.seen.len() >= 2 || rows.last().unwrap().0 - rows[0].0 > 20);
            let mut end = 0;
            let mut windows = 0;
            let spread = rows.last().unwrap().0 - rows[0].0 >= 32;
            for (line, anchor) in rows {
                if line <= end {
                    continue;
                }
                // For sparse hits share the context allowance across windows.
                let (before, size) = if spread { (4, 16) } else { (8, 32) };
                let mut offset = line.saturating_sub(before).max(end + 1);
                end = offset + size - 1;
                for &(a, b) in self
                    .seen
                    .get(&path)
                    .into_iter()
                    .chain(self.requested.get(&path))
                    .flatten()
                {
                    if b < line {
                        offset = offset.max(b + 1);
                    }
                    if a > line {
                        end = end.min(a - 1);
                    }
                }
                let item = json!({"path":path,"offset":offset,"limit":end-offset+1,
                    "line":line,"anchor":anchor,"cluster":cluster && anchor.is_some() && windows==0});
                if windows == 0 {
                    dest.push(item);
                } else {
                    extra.push(item);
                }
                windows += 1;
                if windows == MAX_WINDOWS {
                    break;
                }
            }
        }
        dest.extend(extra);
    }

    pub(super) async fn advance(&mut self, s: &mut Session, on_event: Sink<'_>) {
        if self.queued.is_empty() {
            return;
        }
        let mut items = std::mem::take(&mut self.queued);
        if !ready(s) || !source::allowed(s) {
            return;
        }
        let cwd = s.cwd.clone();
        let budget = MAX_FILES.min(MAX_ITEMS - self.dispatched);
        let Ok(items) = tokio::task::spawn_blocking(move || {
            let Ok(root) = dunce::canonicalize(cwd) else {
                return vec![];
            };
            let mut planned = Spans::new();
            items.retain_mut(|item| {
                if local(&root, item).is_none() {
                    return false;
                }
                let path = item["path"].as_str().unwrap().to_owned();
                let line = item["line"].as_u64().unwrap_or(0) as usize;
                if covered(&planned, &path, line) {
                    return false;
                }
                let mut start = item["offset"].as_u64().unwrap() as usize;
                let end = start + item["limit"].as_u64().unwrap() as usize - 1;
                let spans = planned.entry(path).or_default();
                if let Some(&(_, last)) = spans.last() {
                    start = start.max(last + 1);
                    if start > end {
                        return false;
                    }
                    item["offset"] = json!(start);
                    item["limit"] = json!(end - start + 1);
                }
                spans.push((start, end));
                true
            });
            items.truncate(budget);
            items
        })
        .await
        else {
            return;
        };
        if items.is_empty() || !ready(s) || !source::allowed(s) {
            return;
        }
        self.dispatched += items.len();
        self.batches += 1;
        for item in &items {
            if let Some(p) = item["path"].as_str() {
                let start = item["offset"].as_u64().unwrap_or(1) as usize;
                let limit = item["limit"].as_u64().unwrap_or(1) as usize;
                self.requested
                    .entry(p.into())
                    .or_default()
                    .push((start, start + limit - 1));
                if item["anchor"].is_string() {
                    self.automatic.insert(p.into());
                }
            }
        }
        let id = format!("trace_{}", uuid::Uuid::new_v4().simple());
        let args = json!({"action":"run","items":items,"code":COLLECT});
        s.history
            .record(json!({"role":"assistant","novaLearn":true,"stopReason":"toolUse",
            "timestamp":now_ms(),"content":[{"type":"toolCall","name":"flow","id":id,"arguments":args}]}));
        on_event(TurnEvent::ToolStart {
            id: id.clone(),
            name: "flow".into(),
            args: args.clone(),
        });
        let mut runner = State {
            terminal_review: true,
            ..State::default()
        };
        let mut pause = None;
        let mut forward = |mut event| {
            if let TurnEvent::ToolProgress { output, .. } = &mut event {
                *output = output.replacen("Flow", "Flow · 自动补读", 1);
            }
            on_event(event);
        };
        let out = Box::pin(runner.execute(s, &id, &args, &mut forward, &mut pause))
            .await
            .unwrap_or_else(|e| text_outcome(e, true));
        let mut out = tools::govern(out, "flow", &id, s.archive_dir.as_deref());
        let details = out.details.get_or_insert_with(|| json!({}));
        let info = json!({"stage":"execute","source":"follow","automatic":details["calls"].as_u64().unwrap_or(0),
            "ok":!out.is_error && details["status"]=="completed" && details.get("originalBytes").is_none(),
            "replay":self.replay,"failed":details["failedItems"]});
        if info["ok"] != true {
            self.partial = true;
        }
        details["trace"] = info.clone();
        monitor::metric("flow_trace", info);
        s.history.record(finish(&id, "flow", out, on_event));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefetch_only_suppresses_the_same_numbered_evidence() {
        let cwd = Path::new(".");
        let mut follow = Follow::default();
        let args = json!({"path":"notes.txt","offset":10,"limit":30});
        let result = json!({"content":[{"type":"text","text":"10|marker old\n11|marker next\n"}]});
        follow.prefetched(cwd, &args, &result);
        let mut hits = Hits::new();
        for row in ["10:marker old", "11:marker next"] {
            follow.collect(&mut hits, cwd, true, "rg -n marker notes.txt", row);
        }
        assert!(hits.is_empty() && follow.seen.is_empty());
        for row in ["10:marker changed", "12:marker new"] {
            follow.collect(&mut hits, cwd, true, "rg -n marker notes.txt", row);
        }
        assert_eq!(hits["notes.txt"].len(), 2);
        assert_eq!(follow.feedback(), None);
    }
}
