//! Infer one bounded map from successful native receipts, never from model prose.
//! The only executable code is the host template. Learned rules are typed data.
use super::*;
use serde::{Deserialize, Serialize};
use std::path::Path;

const MAX_ITEMS: usize = 24;
const MAX_BYTES: u64 = 24 * 1024;
const CODE: &str = r#"const r=await call('read',item);
if(!r.ok)throw Error(r.text.slice(0,240));
if(!r.text.startsWith((item.offset||1)+'|')||r.text.includes('\n\n[Showing lines '))throw Error('incomplete');
return {path:item.path,text:r.text}"#;

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
enum Origin { Named, Manifest, Search }

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rule {
    origin: Origin,
    // None binds both coordinates from the current producer, never old values.
    fixed: Option<Window>,
    cooldown: bool,
}

impl Rule {
    pub(super) fn bind_files(&self) -> bool { self.origin == Origin::Named }

    fn valid(&self) -> bool {
        !self.cooldown && self.fixed.as_ref().map_or(self.origin != Origin::Named, Window::valid)
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    offset: Option<u64>,
    limit: Option<u64>,
}

impl Window {
    fn valid(&self) -> bool {
        self.offset.is_none_or(|n| (1..=1_000_000).contains(&n))
            && self.limit.is_none_or(|n| (1..=2000).contains(&n))
    }

    fn args(&self, path: &str) -> Value {
        let mut args = json!({"path":path});
        if let Some(n) = self.limit { args["limit"] = json!(n); }
        if let Some(n) = self.offset { args["offset"] = json!(n); }
        args
    }
}

struct Candidate {
    origin: Origin,
    source: Option<String>,
    targets: Vec<String>,
    windows: BTreeMap<String,Window>,
    rule: Option<Rule>,
    // Keep at most two small receipts in memory for a no-I/O VM check.
    samples: Vec<(Value, String)>,
    seen: BTreeSet<String>,
}

struct RunStats {
    rule: Rule,
    items: Vec<Value>,
    repeated: BTreeSet<usize>,
    ok: bool,
}

#[derive(Default)]
pub(super) struct Trace {
    pending: Option<Box<Candidate>>,
    ran: Option<RunStats>,
}

fn wants_all(text: &str, named_list: bool) -> bool {
    // A single, directly enumerated input list needs no special trigger phrase.
    // Indirect inputs require an explicit request for the whole set.
    let lower = text.replace("分别", "逐个").replace("不要修改文件", "")
        .replace("只返回摘要", "").replace("do not modify files", "");
    let words: BTreeSet<_> = lower.split(|c: char| !c.is_ascii_alphabetic()).collect();
    let has = |list: &[&str]| list.iter().any(|t| lower.contains(t));
    let word = |list: &[&str]| list.iter().any(|t| words.contains(t));
    (named_list || has(&["所有", "全部", "逐个", "逐一", "每个", "每份", "各个", "每一个", "挨个", "对比", "比较"])
        || word(&["each", "every", "all", "compare"]))
        && !has(&["不", "别读", "别查", "别看", "除", "只", "仅", "跳过", "忽略", "先", "如果", "若", "停止",
            "禁止", "排除", "确认后", "任选", "随机", "抽样", "前几个", "选一", "或者", "任一", "以外", "无需", "写入", "另存", "输出到", "don't"])
        && !word(&["no", "not", "except", "exclude", "excluding", "skip", "ignore", "only",
            "unless", "until", "if", "or", "without", "sample", "avoid", "never", "stop"])
}

fn valid_list(cwd: &Path, paths: &[String]) -> bool {
    let mut unique = BTreeSet::new();
    (3..=MAX_ITEMS).contains(&paths.len()) && paths.iter().all(|p| {
        p.trim() == p && source::relative(cwd, p).as_ref() == Some(p) && unique.insert(p.to_lowercase())
    })
}

// Accept only a complete JSON list from the requested index, not arbitrary
// path-looking substrings in a tool response. A truncated read is not a list.
fn manifest(text: &str, windows: &mut BTreeMap<String,Window>) -> Option<Vec<String>> {
    if text.len() > 16 * 1024 { return None; }
    let mut raw = String::new();
    for (i, line) in text.lines().enumerate() {
        let (n, value) = line.split_once('|')?;
        if n.parse::<usize>().ok()? != i+1 { return None; }
        raw.push_str(value);
        raw.push('\n');
    }
    let doc: Value = serde_json::from_str(&raw).ok()?;
    let rows = if doc.is_array() { &doc } else {
        if doc.as_object()?.len() != 1 { return None; }
        doc.get("files").or_else(|| doc.get("items"))?
    };
    rows.as_array()?.iter().map(|v| {
        if let Some(name) = v.as_str() { return Some(name.to_owned()); }
        let path = v["path"].as_str()?.to_owned();
        if v.as_object()?.len() != 1 {
            if v.as_object()?.len() != 3 { return None; }
            let window = Window { offset: Some(v["offset"].as_u64()?), limit: Some(v["limit"].as_u64()?) };
            if !window.valid() { return None; }
            windows.insert(path.clone(), window);
        }
        Some(path)
    }).collect()
}

impl Trace {
    pub(super) fn new(s: &Session, task: &Task, learned: Option<&Rule>) -> Self {
        let mut trace = Self::default();
        if !source::allowed(s) { return trace; }
        let Some(user) = s.history.items().last() else { return trace };
        let mut text = text_content(&user["content"]);
        for file in &task.files { text = text.replace(file, " "); }
        let text = text.to_ascii_lowercase();
        if !wants_all(&text, task.single_list && task.files.len() >= 3) { return trace; }
        let mentions = |words: &[&str]| words.iter().any(|w| text.contains(w));
        let (origin, source, targets) = match task.files.as_slice() {
            [path] if path.ends_with(".json") && source::relative(&s.cwd,path).is_some()
                && mentions(&["清单", "列表", "索引", "manifest", "list", "index"]) =>
                (Origin::Manifest, Some(path.clone()), vec![]),
            [] if mentions(&["检索结果", "搜索结果", "匹配文件", "命中文件", "search results", "matching files"]) =>
                (Origin::Search, None, vec![]),
            files if task.single_list && valid_list(&s.cwd, files) => (Origin::Named, None, files.to_vec()),
            _ => return trace,
        };
        if learned.is_some_and(|r| r.origin != origin || !r.valid()) {
            monitor::reason("cooldown");
            return trace;
        }
        monitor::reason(if learned.is_some() { "binding" } else { "observing" });
        trace.pending = Some(Box::new(Candidate {
            origin, source, targets, windows: BTreeMap::new(), rule: learned.cloned(),
            samples: vec![], seen: BTreeSet::new(),
        }));
        trace
    }

    pub(super) fn stop(&mut self) { self.pending = None; }
    pub(super) fn active(&self) -> bool { self.pending.is_some() || self.ran.is_some() }

    pub(super) fn observe(&mut self, s: &Session, calls: &[Call], results: &[Value]) {
        if let Some(stats) = &mut self.ran {
            for (_,name,args) in calls {
                if name != "read" { continue; }
                if let Some(i) = stats.items.iter().position(|a| a == args) { stats.repeated.insert(i); }
            }
        }
        if let Some(c) = &mut self.pending {
            if c.observe(s, calls, results).is_none() {
                monitor::metric("flow_trace",json!({
                    "stage":"skip","reason":"unmatched","observed":c.seen.len()
                }));
                self.stop();
            }
        }
    }

    pub(super) fn finish(self, invalid: bool) -> Option<Rule> {
        let mut stats = self.ran?;
        let repeated = stats.repeated.len();
        stats.rule.cooldown = invalid || !stats.ok || repeated * 2 >= stats.items.len();
        monitor::metric("flow_trace", json!({
            "stage":"feedback","automatic":stats.items.len(),"repeated":repeated,"cooldown":stats.rule.cooldown
        }));
        Some(stats.rule)
    }
}

impl Candidate {
    fn observe(&mut self, s: &Session, calls: &[Call], results: &[Value]) -> Option<()> {
        if calls.len() != results.len() { return None; }
        if self.targets.is_empty() {
            // A consumer submitted alongside its supposed producer cannot
            // establish a data dependency on that result.
            let [(_,name,args)] = calls else { return None };
            if !tool_succeeded(name, &results[0]) { return None; }
            let text = text_content(&results[0]["content"]);
            self.targets = match self.origin {
                Origin::Manifest if name == "read" && args["path"].as_str() == self.source.as_deref()
                    && args.get("limit").is_none() && args.get("offset").is_none_or(|n| n == 1) =>
                    manifest(&text,&mut self.windows)?,
                Origin::Search if name == "polaris" && source::local(s,args) => {
                    let count: usize = text.lines().take(12).find_map(|l| l.strip_prefix("文件清单（"))?
                        .split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
                    let ranges = source::manifest(&s.cwd, &text);
                    if ranges.len() != count { return None; }
                    for (path, spans) in ranges {
                        let &[(start,end)] = spans.as_slice() else { return None };
                        let window = Window { offset:Some(start as u64), limit:Some((end-start+1) as u64) };
                        if !window.valid() { return None; }
                        self.windows.insert(path, window);
                    }
                    self.windows.keys().cloned().collect()
                }
                _ => return None,
            };
            let fixed = self.windows.is_empty();
            return (valid_list(&s.cwd, &self.targets)
                && (fixed || self.windows.len() == self.targets.len())
                && self.rule.as_ref().is_none_or(|r| r.fixed.is_some() == fixed)
                && !self.source.as_ref().is_some_and(|p| self.targets.contains(p))).then_some(());
        }
        for ((_,name,args),result) in calls.iter().zip(results) {
            if name != "read" || !tool_succeeded(name,result) { return None; }
            let raw = args["path"].as_str()?;
            let path = source::relative(&s.cwd,raw)?;
            let window = Window { offset:args["offset"].as_u64(), limit:args["limit"].as_u64() };
            let fixed = if self.windows.is_empty() { Some(window.clone()) } else {
                if self.windows.get(&path)? != &window { return None; }
                None
            };
            let rule = Rule { origin:self.origin, fixed, cooldown:false };
            if !rule.valid() || &window.args(raw) != args || !self.targets.contains(&path)
                || !self.seen.insert(path) || self.rule.as_ref().is_some_and(|r| r != &rule)
            { return None; }
            let text = text_content(&result["content"]);
            if text.len() > 8192 || !text.starts_with(&format!("{}|",window.offset.unwrap_or(1)))
                || sensitive(&text) { return None; }
            self.rule = Some(rule);
            if self.samples.len() < 2 { self.samples.push((args.clone(), text)); }
        }
        Some(())
    }

    fn ready(&self) -> bool {
        self.rule.is_some() && self.targets.len() > self.seen.len()
            && (self.samples.len() == 2 || self.seen.is_empty())
    }

    // Check actual arguments and output against both observations. No calls
    // from this VM are forwarded to the tool dispatcher.
    async fn verify(&self, s: &Session) -> Option<()> {
        if self.samples.is_empty() { return Some(()); }
        let items: Vec<_> = self.samples.iter().map(|(args,_)|args).collect();
        let mut vm = None;
        let frame = engine::Engine::step(&mut vm, json!({"code":CODE,"items":items}), s.cancelled.clone()).await.ok()?;
        let requests = frame["requests"].as_array()?;
        if requests.len() != items.len() { return None; }
        let mut results = vec![];
        for (req,(args,text)) in requests.iter().zip(&self.samples) {
            if req["name"] != "read" || &req["args"] != args { return None; }
            results.push(json!({"id":req["id"],"value":{"ok":true,"text":text}}));
        }
        let out = engine::Engine::step(&mut vm, json!({"results":results}), s.cancelled.clone()).await.ok()?;
        let rows = out["results"].as_array()?;
        (rows.len() == items.len() && rows.iter().zip(&self.samples).enumerate().all(|(i,(row,(args,text)))|
            row["index"] == i && row["value"] == json!({"path":args["path"],"text":text}))).then_some(())
    }
}

// The cost check is conservative even for small requested line ranges.
// No broad scan, out-of-project path, symlink, special file or partial prefix.
fn affordable(cwd: &Path, paths: &[String]) -> bool {
    let Ok(root) = dunce::canonicalize(cwd) else { return false };
    let mut total = 0;
    for path in paths {
        let file = root.join(path);
        if dunce::canonicalize(&file).ok().as_ref() != Some(&file) { return false; }
        let Ok(meta) = file.metadata() else { return false };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_BYTES { return false; }
        total += meta.len();
    }
    total <= MAX_BYTES
}

fn group_failures(out: &mut ToolOutcome, items: &[Value]) {
    let Some(part) = out.content.first_mut() else { return };
    let Some(text) = part["text"].as_str() else { return };
    let Ok(mut body) = serde_json::from_str::<Value>(text) else { return };
    let Some(rows) = body["results"].as_array() else { return };
    let mut groups: BTreeMap<&str,Vec<&Value>> = BTreeMap::new();
    for (row,item) in rows.iter().zip(items) {
        if let Some(error) = row["error"].as_str() {
            let key = if error == "Error: incomplete" { "incomplete" } else { "read_failed" };
            groups.entry(key).or_default().push(&item["path"]);
        }
    }
    if !groups.is_empty() {
        body["review"] = json!(groups);
        part["text"] = Value::String(body.to_string());
    }
}

impl State {
    pub(in crate::lyra::turn) async fn advance(&mut self, s: &mut Session, on_event: Sink<'_>) {
        if self.active.is_none() && !self.lesson.as_ref().is_some_and(|l| l.trace.active() || l.replaying) {
            if let Some(follow) = &mut self.follow {
                Box::pin(follow.advance(s,on_event)).await;
            }
        }
        let Some(lesson) = &mut self.lesson else { return };
        if !lesson.trace.pending.as_deref().is_some_and(Candidate::ready)
            || self.active.is_some() || !ready(s) || !source::allowed(s)
        { return; }
        let candidate = *lesson.trace.pending.take().unwrap();
        let cwd = s.cwd.clone();
        let paths = candidate.targets.clone();
        let source = candidate.source.clone();
        if !tokio::task::spawn_blocking(move || {
            source.is_none_or(|path| affordable(&cwd,&[path])) && affordable(&cwd,&paths)
        }).await.unwrap_or(false) {
            monitor::metric("flow_trace",json!({"stage":"skip","reason":"scope_or_size"}));
            return;
        }
        if candidate.verify(s).await.is_none() {
            monitor::metric("flow_trace",json!({"stage":"skip","reason":"verification"}));
            return;
        }
        if !ready(s) || Book::for_session(s).as_ref() != Some(&lesson.book) { return; }

        let Some(rule) = candidate.rule else { return };
        let Some(items) = candidate.targets.iter().filter(|p| !candidate.seen.contains(*p))
            .map(|p|rule.fixed.as_ref().or_else(||candidate.windows.get(p)).map(|w|w.args(p)))
            .collect::<Option<Vec<_>>>() else { return };
        let observed = candidate.seen.len();
        let id = format!("trace_{}", uuid::Uuid::new_v4().simple());
        let args = json!({"action":"run","items":items,"code":CODE});
        s.history.record(json!({
            "role":"assistant","novaLearn":true,"stopReason":"toolUse","timestamp":now_ms(),
            "content":[{"type":"toolCall","name":"flow","id":id,"arguments":args}]
        }));
        // Isolate execution so its own calls cannot become demonstrations,
        // overwrite a suspended decision or certify a final answer.
        let mut runner = State::default();
        on_event(TurnEvent::ToolStart { id:id.clone(), name:"flow".into(), args:args.clone() });
        let mut pause = None;
        let label = if observed == 0 { "自动复用" } else { "自动接手" };
        let mut progress = |mut event| {
            if let TurnEvent::ToolProgress { id: key, output } = &mut event {
                if *key == id { *output = output.replacen("Flow", &format!("Flow · {label}"), 1); }
            }
            on_event(event);
        };
        let mut out = Box::pin(runner.execute(s, &id, &args, &mut progress, &mut pause)).await
            .unwrap_or_else(|e|text_outcome(e,true));
        // No work remains behind these decisions. Deliver all failures and
        // successful evidence together rather than forcing an empty resume.
        if out.is_error { group_failures(&mut out, &items); }
        let mut out = tools::govern(out, "flow", &id, s.archive_dir.as_deref());
        let details = out.details.get_or_insert_with(|| json!({}));
        let ok = !out.is_error && details["status"] == "completed" && details.get("originalBytes").is_none();
        let info = json!({"stage":"execute","source":rule.origin,"observed":observed,
            "automatic":details["calls"].as_u64().unwrap_or(0),"replay":observed==0,
            "failed":details["failedItems"],"ok":ok});
        details["trace"] = info.clone();
        monitor::metric("flow_trace", info);
        let result = finish(&id, "flow", out, on_event);
        s.history.record(result);
        lesson.stop_reads();
        if lesson.steps.is_empty() { lesson.steps.push("read".into()); }
        lesson.trace.ran = Some(RunStats { rule, items, repeated:BTreeSet::new(), ok });
    }
}
