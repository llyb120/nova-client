//! Infer one bounded map from successful native receipts, never from model prose.
//! The only executable code is the host template. Learned rules are typed data.
use super::*;
use serde::{Deserialize, Serialize};
use std::path::Path;

const MAX_ITEMS: usize = 24;
const MAX_BYTES: u64 = 24 * 1024;
const CODE: &str = "const r=await call('read',item);if(!r.ok)throw Error('read');return {path:item.path,text:r.text}";

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
enum Origin { Named, Manifest, Search }

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rule {
    origin: Origin,
    offset: Option<u64>,
    limit: Option<u64>,
    cooldown: bool,
}

impl Rule {
    pub(super) fn bind_files(&self) -> bool { self.origin == Origin::Named }

    fn valid(&self) -> bool {
        !self.cooldown && self.offset.is_none_or(|n| (1..=1_000_000).contains(&n))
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
    pending: Option<Candidate>,
    ran: Option<RunStats>,
}

fn wants_all(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let words: BTreeSet<_> = lower.split(|c: char| !c.is_ascii_alphabetic()).collect();
    let has = |list: &[&str]| list.iter().any(|t| lower.contains(t));
    let word = |list: &[&str]| list.iter().any(|t| words.contains(t));
    (has(&["所有", "全部", "逐个", "逐一", "每个", "每份", "各个", "分别", "每一个", "挨个"])
        || word(&["each", "every", "all"]))
        && !has(&["不", "别读", "别查", "别看", "除", "只", "仅", "跳过", "忽略", "先", "如果", "若", "停止",
            "禁止", "排除", "确认后", "任选", "随机", "抽样", "前几个", "don't"])
        && !word(&["no", "not", "except", "exclude", "excluding", "skip", "ignore", "only",
            "unless", "until", "if", "without", "sample", "avoid", "never", "stop"])
}

fn valid_list(cwd: &Path, paths: &[String]) -> bool {
    let mut unique = BTreeSet::new();
    (3..=MAX_ITEMS).contains(&paths.len()) && paths.iter().all(|p| {
        source::relative(cwd, p).as_ref() == Some(p) && unique.insert(p.to_lowercase())
    })
}

// Accept only a complete JSON list from the requested index, not arbitrary
// path-looking substrings in a tool response. A truncated read is not a list.
fn manifest(text: &str) -> Option<Vec<String>> {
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
        v.as_str().or_else(|| v.get("path")?.as_str()).map(str::to_owned)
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
        if !wants_all(&text) { return trace; }
        let mentions = |words: &[&str]| words.iter().any(|w| text.contains(w));
        let (origin, source, targets) = match task.files.as_slice() {
            [path] if path.ends_with(".json") && source::relative(&s.cwd,path).is_some()
                && mentions(&["清单", "列表", "索引", "manifest", "list", "index"]) =>
                (Origin::Manifest, Some(path.clone()), vec![]),
            [] if mentions(&["检索结果", "搜索结果", "匹配文件", "命中文件", "search results", "matching files"]) =>
                (Origin::Search, None, vec![]),
            files if valid_list(&s.cwd, files) => (Origin::Named, None, files.to_vec()),
            _ => return trace,
        };
        if learned.is_some_and(|r| r.origin != origin || !r.valid()) { return trace; }
        trace.pending = Some(Candidate {
            origin, source, targets, rule: learned.cloned(), samples: vec![], seen: BTreeSet::new(),
        });
        trace
    }

    pub(super) fn stop(&mut self) { self.pending = None; }

    pub(super) fn observe(&mut self, s: &Session, calls: &[Call], results: &[Value]) {
        if let Some(stats) = &mut self.ran {
            for (_,name,args) in calls {
                if name != "read" { continue; }
                if let Some(i) = stats.items.iter().position(|a| a == args) { stats.repeated.insert(i); }
            }
        }
        if let Some(c) = &mut self.pending {
            if c.observe(s, calls, results).is_none() { self.stop(); }
        }
    }

    pub(super) fn finish(self, invalid: bool) -> Option<Rule> {
        let mut stats = self.ran?;
        let repeated = stats.repeated.len();
        stats.rule.cooldown = invalid || !stats.ok || repeated * 2 >= stats.items.len();
        crate::session_diagnostics::record_metric("flow_trace", json!({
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
                    manifest(&text)?,
                Origin::Search if name == "polaris" && source::local(s,args) =>
                    source::manifest(&s.cwd, &text).into_keys().collect(),
                _ => return None,
            };
            return (valid_list(&s.cwd, &self.targets)
                && !self.source.as_ref().is_some_and(|p| self.targets.contains(p))).then_some(());
        }
        for ((_,name,args),result) in calls.iter().zip(results) {
            if name != "read" || !tool_succeeded(name,result) { return None; }
            let raw = args["path"].as_str()?;
            let path = source::relative(&s.cwd,raw)?;
            let rule = Rule {
                origin: self.origin, offset: args["offset"].as_u64(), limit: args["limit"].as_u64(),
                cooldown: false,
            };
            if !rule.valid() || &rule.args(raw) != args || !self.targets.contains(&path)
                || !self.seen.insert(path) || self.rule.as_ref().is_some_and(|r| r != &rule)
            { return None; }
            let text = text_content(&result["content"]);
            if text.len() > 8192 || !text.starts_with(&format!("{}|",rule.offset.unwrap_or(1)))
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

impl State {
    pub(in crate::lyra::turn) async fn advance(&mut self, s: &mut Session, on_event: Sink<'_>) {
        let Some(lesson) = &mut self.lesson else { return };
        if !lesson.trace.pending.as_ref().is_some_and(Candidate::ready)
            || self.active.is_some() || !ready(s) || !source::allowed(s)
        { return; }
        let candidate = lesson.trace.pending.take().unwrap();
        let cwd = s.cwd.clone();
        let paths = candidate.targets.clone();
        if !tokio::task::spawn_blocking(move || affordable(&cwd, &paths)).await.unwrap_or(false)
            || candidate.verify(s).await.is_none() || !ready(s)
            || Book::for_session(s).as_ref() != Some(&lesson.book)
        { return; }

        let rule = candidate.rule.unwrap();
        let items: Vec<_> = candidate.targets.iter().filter(|p| !candidate.seen.contains(*p))
            .map(|p|rule.args(p)).collect();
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
        let mut out = Box::pin(runner.execute(s, &id, &args, on_event, &mut pause)).await
            .unwrap_or_else(|e|text_outcome(e,true));
        let info = json!({"stage":"execute","source":rule.origin,"observed":observed,
            "automatic":items.len(),"replay":observed==0,"ok":!out.is_error});
        out.details.get_or_insert_with(|| json!({}))["trace"] = info.clone();
        crate::session_diagnostics::record_metric("flow_trace", info);
        let out = tools::govern(out, "flow", &id, s.archive_dir.as_deref());
        let result = finish(&id, "flow", out, on_event);
        let ok = tool_succeeded("flow",&result) && result["details"]["status"] == "completed"
            && result["details"].get("originalBytes").is_none();
        s.history.record(result);
        lesson.stop_reads();
        if lesson.steps.is_empty() { lesson.steps.push("read".into()); }
        lesson.trace.ran = Some(RunStats { rule, items, repeated:BTreeSet::new(), ok });
    }
}
