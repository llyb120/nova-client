//! Bind fresh tool receipts to a fixed read-only script. No model-written
//! control flow, replayed command, or source text from an earlier task.
use super::*;
use std::path::Path;

const MAX_FILES: usize = 4;
const MAX_ITEMS: usize = 8;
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
    allow_search: bool,
    pending: Vec<Value>,
    seen: Spans,
    requested: Spans,
    queued: Vec<Value>,
    dispatched: usize,
    // Learn a dependency, not a prompt or a file. A confirmed manual
    // read can unlock the same small fan-out on a different live search.
    pub(super) learned: bool,
    confirmed: bool,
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
    if item["cluster"] == true && meta.len() <= 3072 && item["line"].as_u64()? <= 160 {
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
fn hit(cwd: &Path, roots: &[String], row: &str) -> Option<(String, usize, String)> {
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
        self.requested.clear();
        self.confirmed = false;
        self.learned = false;
    }

    pub(super) fn feedback(&self) -> Option<bool> {
        if self.automatic.is_empty() || !self.allow_search {
            return None;
        }
        if self.partial || self.repeated.len() * 2 >= self.automatic.len() {
            return Some(false);
        }
        self.confirmed.then_some(true)
    }

    fn observe_read(&mut self, cwd: &Path, args: &Value, result: &Value, pending: &[Value]) -> bool {
        let Some(path) = args["path"].as_str().and_then(|p| source::relative(cwd, p)) else {
            return false;
        };
        let text = text_content(&result["content"]);
        let start = args["offset"].as_u64().unwrap_or(1) as usize;
        let count = text
            .lines()
            .take(2000)
            .enumerate()
            .take_while(|(i, l)| {
                l.split_once('|').and_then(|(n, _)| n.parse::<usize>().ok()) == Some(start.saturating_add(*i))
            })
            .count();
        if start == 0 || count == 0 || self.seen.len() >= 128 {
            return false;
        }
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
        args.as_object().is_some_and(|a| a.len() == 1)
            && pending.iter().any(|item| {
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

    pub(super) fn observe(&mut self, s: &Session, calls: &[Call], results: &[Value]) {
        let pending = std::mem::take(&mut self.pending);
        self.queued.clear();
        self.replay = false;
        if !source::allowed(s) || !ready(s) || calls.iter().any(|(id, _, _)| id.starts_with("learn_")) {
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
        for ((_, name, args), result) in calls.iter().zip(results) {
            if name == "read" && tool_succeeded(name, result) {
                matched |= self.observe_read(&s.cwd, args, result, &pending);
            }
        }
        if self.dispatched >= MAX_ITEMS {
            self.queued.clear();
            return;
        }
        if matched
            && calls.iter().all(|(_, name, _)| name == "read")
            && results.iter().all(|r| tool_succeeded("read", r))
        {
            self.confirmed = true;
            self.queued.extend(
                pending
                    .into_iter()
                    .filter(|v| v["path"].as_str().is_some_and(|p| !self.seen.contains_key(p))),
            );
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
            if !tool_succeeded(name, result) {
                if result["details"]["exitCode"]
                    .as_i64()
                    .is_some_and(|code| code != 0)
                {
                    for row in text_content(&result["content"]).lines().take(60) {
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
            let Some(roots) = search::numbered_roots(args, ps, &s.cwd) else {
                if search::observation(args, ps, &s.cwd) {
                    continue;
                }
                self.queued.clear();
                return;
            };
            for row in text_content(&result["content"]).lines().take(120) {
                let Some((path, n, anchor)) = hit(&s.cwd, &roots, row) else {
                    continue;
                };
                if !covered(&self.seen, &path, n) && !covered(&self.requested, &path, n) {
                    hits.entry(path).or_default().push((n, Some(anchor)));
                }
            }
        }

        // A broad inventory gives no reliable signal about which files to
        // open. Keep the original search results and avoid guessing a top N.
        if hits.len() > MAX_FILES {
            monitor::metric(
                "flow_trace",
                json!({"stage":"skip","reason":"broad","files":hits.len()}),
            );
            hits.clear();
        }
        let mut ranked: Vec<_> = hits.into_iter().collect();
        ranked.sort_by_key(|(_, rows)| std::cmp::Reverse(rows.len()));
        // One unambiguous target, an active read sequence or a learned
        // dependency can be bound immediately. Otherwise wait one batch
        // for a real native read to verify the relationship.
        let opening = self.seen.is_empty();
        self.replay = opening && self.learned && !self.partial && (2..=MAX_FILES).contains(&ranked.len());
        let wait = opening && ranked.len() > 1 && !self.replay;
        for (path, rows) in ranked.into_iter().take(MAX_FILES) {
            let (line, anchor) = &rows[0];
            let offset = line.saturating_sub(8).max(1);
            let cluster = anchor.is_some() && rows.iter().any(|(n, _)| n.abs_diff(*line) > 20);
            let item =
                json!({"path":path,"offset":offset,"limit":32,"line":line,"anchor":anchor,"cluster":cluster});
            if wait {
                self.pending.push(item);
            } else {
                self.queued.push(item);
            }
        }
        self.queued.truncate(MAX_FILES.min(MAX_ITEMS - self.dispatched));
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
        let Ok(items) = tokio::task::spawn_blocking(move || {
            let Ok(root) = dunce::canonicalize(cwd) else {
                return vec![];
            };
            items.retain_mut(|item| local(&root, item).is_some());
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
