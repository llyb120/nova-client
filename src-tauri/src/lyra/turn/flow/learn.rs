//! Learn is local to the scheduler. A hit reruns real reads through the same
//! checked Flow entry. No model call to classify a task or to write a memory.
pub(super) mod source;
pub(super) mod projection;
mod store;
pub(super) mod guide;
mod trace;
mod follow;
mod links;
mod trial;

use super::*;
use crate::lyra::history::{now_ms, user_message};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use store::{Book, Entry, Program};
pub(super) use trial::Trial;
pub(super) use follow::Follow;

fn hash(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}

fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [".env", ".pem", ".key", ".pfx", "secret", "credential", "password", "apikey",
     "api_key", "api-key", "token", "authorization", "bearer ", "cookie", "id_rsa",
     "id_ed25519", "-----begin", "密码", "密钥", "令牌", "验证码", "私钥"]
        .iter().any(|w| lower.contains(w))
}

struct Task {
    key: String,
    template: Option<String>,
    terms: BTreeSet<String>,
    files: Vec<String>,
    single_list: bool,
}

impl Task {
    fn paths() -> &'static regex::Regex {
        static PATHS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        PATHS.get_or_init(|| regex::Regex::new(
            r"[a-zA-Z0-9_./-]+\.[a-zA-Z][a-zA-Z0-9]{0,11}"
        ).unwrap())
    }

    fn from_user(msg: &Value) -> Option<Self> {
        let [part] = msg["content"].as_array()?.as_slice() else { return None };
        if msg["role"] != "user" || part["type"] != "text" || part.get("novaAttachment").is_some() {
            return None;
        }
        let mut text = part["text"].as_str()?.trim().trim_end_matches(['。', '！', '？']);
        if text.is_empty() || text.len() > 8192 || sensitive(text)
            || ["上次", "刚才", "之前的", "继续", "上述", "上面", "如前", "不要复用", "重新规划"]
                .iter().any(|w| text.contains(w))
        {
            return None;
        }
        for prefix in ["麻烦", "请", "帮我"] {
            text = text.strip_prefix(prefix).unwrap_or(text).trim_start();
        }
        if text.chars().count() < 3 { return None; }
        let terms = crate::tool_experience::terms(text).iter().take(64).map(|t| hash(t)).collect();
        let paths = Self::paths();
        let mut files = Vec::new();
        let mut shape = String::new();
        let mut end = 0;
        for m in paths.find_iter(text) {
            let path = m.as_str();
            let between = &text[end..m.start()];
            if path.split('/').any(|p| p.starts_with('.') || p.is_empty())
                || between.ends_with(['\\', ':', '@', '~']) || path.len() > 256
                || matches!(path.rsplit('.').next()?.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "pdf" | "exe" | "zip")
            {
                return None;
            }
            if files.is_empty() || !matches!(between.trim(), "" | "," | "，" | "、" | "和" | "及") {
                shape.push_str(between);
                shape.push('\0');
            }
            files.push(path.to_string());
            end = m.end();
        }
        shape.push_str(&text[end..]);
        let template = (!files.is_empty()).then(|| hash(&shape));
        let single_list = shape.matches('\0').count() == 1;
        Some(Self { key: hash(text), template, terms, files, single_list })
    }
}

pub(super) struct Lesson {
    book: Book,
    task: Task,
    prior: Option<String>,
    replay: Option<Program>,
    steps: Vec<String>,
    groups: Vec<Vec<String>>,
    candidate: Option<Program>,
    output: Option<(String, String)>,
    invalid: bool,
    // A later successful call may teach a tool order, never restore permission
    // to execute a failed script or to skip final verification.
    recovered: bool,
    reads: Option<Reads>,
    replaying: bool,
    survey: source::Survey,
    trace: trace::Trace,
}

// Fuse consecutive single-step reads only when they cover the requested
// paths in order, with identical ranges and no other work in between.
struct Reads {
    trial: Trial,
    next: usize,
    rendered: String,
}

impl Lesson {
    fn stop_reads(&mut self) {
        if self.reads.take().is_some() && self.steps.len() < 16 { self.steps.push("read".into()); }
    }

    pub(super) fn start(&mut self, code: &str, items: &Value, passive: bool) -> Trial {
        self.stop_reads();
        self.trace.stop();
        self.replaying = self.replay.is_some();
        Trial::new(&self.task, code, items, passive, self.replay.take())
    }

    pub(super) fn failed(&mut self) {
        self.stop_reads();
        self.trace.stop();
        self.invalid = true;
        self.recovered = false;
        self.survey.failed();
        self.candidate = None;
        self.output = None;
    }

    pub(super) async fn settled(&mut self, s: &Session) {
        if !std::mem::take(&mut self.replaying) || !ready(s)
            || (!self.invalid && self.candidate.is_some()) { return; }
        // Also handles failures *after* a decision pause. Drop only the failed
        // revision and allow the model to teach its replacement this turn.
        let book = self.book.clone();
        if let Some(prior) = self.prior.take() {
            let _ = tokio::task::spawn_blocking(move || book.update(Some(&prior), None)).await;
        }
        self.steps.clear();
        self.invalid = false;
    }

    fn record(&mut self, trial: Trial, rendered: String) {
        // Never learn only the tail of a multi-step task. A failed speculative
        // replay gets discarded before its replacement is planned.
        let single = self.steps.is_empty();
        self.steps.extend(trial.steps.iter().take(16 - self.steps.len()).cloned());
        self.candidate = None;
        self.output = None;
        if single && trial.complete() && !self.invalid {
            self.output = Some((trial.fingerprint(&rendered), rendered));
            self.candidate = Some(trial.program);
        }
    }

    pub(super) fn finish(&mut self, trial: Trial, out: &Value, result: &mut ToolOutcome) {
        let Some(rendered) = trial::render(out) else {
            self.failed();
            return;
        };
        if let Some(details) = result.details.as_mut() {
            details["learn"] = json!({"replay":trial.automatic(), "reused":trial.reused});
        }
        self.recovered = !result.is_error && !trial.steps.is_empty();
        self.record(trial, rendered);
    }

    // Never copy tool arguments, commands or observations into a task hint.
    // Keep the boundaries of successful batches across all tool families.
    pub(super) fn group(&mut self, s: &Session, leaves: &[Call], results: &[Value]) {
        self.trace.observe(s, leaves, results);
        if self.groups.len() >= 8 { return; }
        let names: Vec<_> = leaves.iter().zip(results)
            .filter(|(leaf,result)| tool_succeeded(&leaf.1,result))
            .map(|(leaf,_)|leaf.1.clone()).take(16).collect();
        if !names.is_empty() && self.groups.last() != Some(&names) { self.groups.push(names); }
    }

    pub(super) fn observe(&mut self, s: &Session, name: &str, args: &Value, result: &Value) {
        self.survey.observe(s, name, args, result);
    }

    pub(super) fn native(&mut self, s: &Session, call: &Call, result: &Value) {
        let (_, name, args) = call;
        self.observe(s, name, args, result);
        if !tool_succeeded(name, result) {
            self.failed();
            return;
        }
        self.recovered = true;
        if name == "read" && self.steps.is_empty() && !self.invalid {
            let next = self.reads.as_ref().map_or(0, |reads| reads.next);
            if self.task.files.get(next).map(String::as_str) == args["path"].as_str()
                && args["path"].is_string() && args.as_object().is_some_and(|obj|
                    obj.iter().all(|(k,v)| k == "path" || (matches!(k.as_str(),"limit"|"offset") && v.is_u64())))
            {
                let mut params = args.clone();
                params.as_object_mut().unwrap().remove("path");
                let code = format!(
                    "const r=await call('read',{{path:item,...{params}}});if(!r.ok)throw Error('read');return r.text"
                );
                let reads = self.reads.get_or_insert_with(|| Reads {
                    trial: Trial::new(&self.task, &code, &json!(self.task.files), true, None),
                    next: 0, rendered: String::new(),
                });
                if reads.trial.program.code == code {
                    let text = text_content(&result["content"]);
                    let lane = Some(next as u64);
                    let _ = reads.trial.observe(s, name, args, lane);
                    reads.trial.receipt(lane, &text, true);
                    // Output has a 1 MiB VM limit. Do not collapse a batch
                    // that would turn useful single reads into a failed run.
                    if reads.rendered.len() + text.len() < 128 * 1024 && text.len() <= 8192 {
                        if next > 0 { reads.rendered.push('\n'); }
                        reads.rendered.push_str(&text);
                        reads.next += 1;
                        return;
                    }
                }
            }
        }
        self.stop_reads();
        self.candidate = None;
        self.output = None;
        if self.steps.len() < 16 && self.steps.last() != Some(name) {
            self.steps.push(name.clone());
        }
    }
}

fn ready(s: &Session) -> bool {
    enabled(&s.tools) && s.sessions_root.is_some() && s.max_tool_rounds.is_none()
        && !s.cancelled.load(Ordering::SeqCst) && s.steer.lock().unwrap().is_empty()
        && !s.agents.as_ref().is_some_and(|a| a.has_pending() || a.has_ready())
        && tools::pending_bash(&s.session_id).is_none()
}

impl State {
    pub(super) fn observe_batch(&mut self, s:&Session, leaves:&[Call], results:&[Value]) {
        if let Some(lesson) = &mut self.lesson {
            lesson.group(s, leaves, results);
            for (leaf, result) in leaves.iter().zip(results) { lesson.native(s, leaf, result); }
            if lesson.trace.active() || lesson.replaying { return; }
        }
        if let Some(follow) = &mut self.follow { follow.observe(s, leaves, results); }
    }

    pub(in crate::lyra::turn) async fn begin(&mut self, s: &mut Session, on_event: Sink<'_>) -> bool {
        if !ready(s) { return false; }
        let Some(input) = s.history.items().last() else { return false };
        // Live continuations do not need a reusable prompt, a matching lesson
        // or a writable book. In particular a short follow-up can use them.
        if input["role"] == "user" && source::allowed(s) {
            self.follow = Follow::open(input);
        }
        let Some(task) = Task::from_user(input) else { return false };
        let Some(book) = Book::for_session(s) else { return false };
        let Ok((book, task, (found, learned))) = tokio::task::spawn_blocking(move || {
            let hit = book.lookup(&task);
            (book, task, hit)
        }).await else { return false };
        if !ready(s) { return false; }
        if let Some(follow)=&mut self.follow { follow.learned=learned; }
        let mut lesson = Lesson {
            trace: trace::Trace::new(s, &task, found.as_ref()
                .filter(|(_, matched)| *matched).and_then(|(entry, _)| entry.trace.as_ref())),
            book, task, prior: None, replay: None, steps: vec![],
            candidate: None, output: None, invalid: false, recovered: false, reads: None, replaying: false,
            survey: source::Survey::default(), groups: vec![],
        };
        let Some((entry, matched)) = found else {
            self.lesson = Some(lesson);
            return false;
        };
        let exact = lesson.task.key == entry.key;
        if matched { lesson.prior = Some(entry.id); }
        if matched && entry.trace.is_some() {
            self.lesson = Some(lesson);
            return false;
        }
        if exact && matched && !entry.places.is_empty() && source::allowed(s) {
            let cwd = s.cwd.clone();
            let places = entry.places;
            let plan = tokio::task::spawn_blocking(move || source::plan(cwd, places)).await;
            if !ready(s) { return false; }
            if let Ok((args, changed, missing)) = plan {
                if !args.is_empty() {
                    self.lesson = Some(lesson);
                    self.prefetch(s, on_event, args, changed, missing).await;
                    // A survey always needs a model to interpret the current code.
                    return false;
                }
            }
            self.lesson = Some(lesson);
            return false;
        }
        let program = entry.program.filter(|p| matched && (exact || p.bind_files)
            && !lesson.task.files.is_empty() && !sensitive(&p.code) && !p.permits.is_empty());
        let Some(program) = program else {
            let named = |n: &String| s.tools.iter().find(|t|t.name == n.as_str()).map(|t| t.name);
            let steps = if entry.groups.iter().any(|g| g.len()>1) {
                entry.groups.iter().take(8).map(|group|group.iter().take(16)
                    .filter_map(named).collect::<Vec<_>>().join(" + "))
                    .filter(|g|!g.is_empty()).collect::<Vec<_>>().join(" → ")
            } else {
                entry.steps.iter().take(16).filter_map(named).collect::<Vec<_>>().join(" → ")
            };
            if !steps.is_empty() {
                monitor::metric("flow_reuse",json!({"kind":"hint"}));
                let brief: String = steps.chars().take(320).collect();
                s.history.record(user_message(&format!(
                    "[Flow Learn] 相似任务曾用 {brief}。加号表示同轮提交。仅供参考，请按当前任务核验依赖、参数和授权。"
                ), &[]));
            }
            self.lesson = Some(lesson);
            return false;
        };
        let items = if program.bind_files { json!(lesson.task.files) } else { json!([null]) };
        let args = json!({"action":"run","items":items,"code":program.code});
        lesson.replay = Some(program);
        self.lesson = Some(lesson);
        let id = format!("learn_{}", uuid::Uuid::new_v4().simple());
        s.history.record(json!({
            "role":"assistant", "novaLearn":true, "stopReason":"toolUse", "timestamp":now_ms(),
            "content":[{"type":"toolCall","name":"flow","id":id,"arguments":args}]
        }));
        let mut calls = [(id, "flow".into(), args)];
        let (results, _) = Box::pin(self.dispatch(s, &mut calls, on_event)).await;
        if results.first().is_some_and(|v|v["isError"]==false) {
            monitor::metric("flow_reuse",json!({"kind":"script"}));
        }
        for result in results { s.history.record(result); }
        if !ready(s) || self.active.is_some() { return false; }
        let Some(lesson) = &mut self.lesson else { return false };
        let Some((proof, answer)) = &lesson.output else { return false };
        // Only the literal result of a previously verified computation may skip
        // summarization. Check all fresh input receipts as well as the output.
        if !exact || entry.verified.as_ref() != Some(proof) || !ready(s) { return false; }
        // The bridge starts with an empty text buffer. Do not emit a provider turn.
        on_event(TurnEvent::TextDelta(answer.clone()));
        s.history.record(json!({"role":"assistant","novaLearn":true,"stopReason":"stop",
            "content":[{"type":"text","text":answer}],"timestamp":now_ms()}));
        on_event(TurnEvent::AnswerBoundary);
        true
    }

    async fn prefetch(&mut self, s: &mut Session, on_event: Sink<'_>, args: Vec<Value>,
        changed: usize, missing: usize)
    {
        let mut calls: Vec<Call> = args.into_iter().map(|args|
            (format!("learn_{}", uuid::Uuid::new_v4().simple()), "flow".into(), args)).collect();
        let content: Vec<_> = calls.iter().map(|(id,name,args)|
            json!({"type":"toolCall","name":name,"id":id,"arguments":args})).collect();
        s.history.record(json!({"role":"assistant","novaLearn":true,"stopReason":"toolUse",
            "timestamp":now_ms(),"content":content}));
        // A prefetch is not a decision the model made. Do not teach its
        // calls back to Learn or promote an old range on every replay.
        let mut lesson = self.lesson.take();
        let (mut results, _) = Box::pin(self.dispatch(s,&mut calls,on_event)).await;
        let mut index = Vec::new();
        for ((_,name,args),result) in calls.iter().zip(&mut results) {
            if name != "read" || !tool_succeeded(name,result) { continue; }
            if let Some(lesson) = lesson.as_mut() { lesson.survey.prefetched(args,result); }
            if let Some(follow) = self.follow.as_mut() { follow.prefetched(&s.cwd, args, result); }
            if let (Some(path),Some(line)) = (args["path"].as_str(),args["offset"].as_u64()) {
                result["novaEvidence"] = json!({"path":path,"line":line});
                index.push(format!("{path}:{line}"));
            }
        }
        self.lesson = lesson;
        let failed = results.len()-index.len();
        let count = results.len();
        if let Some(last) = results.last_mut() {
            last["novaLearn"] = json!({"kind":"evidence","reads":count,"changed":changed,"missing":missing,"failed":failed});
            if let Some(parts) = last["content"].as_array_mut() {
                let note = format!("[Flow Learn] 同一任务已重读 {count} 段，变化 {changed} 段，未覆盖 {missing} 处，读取失败 {failed} 段。上文原文起点：{}。先用这些原文核对用户要求，覆盖充分就直接回答。有缺口时同轮只补缺项，不必从头检索。最新范围、变化和外部状态仍需核验。",index.join("、"));
                parts.push(json!({"type":"text","text":note}));
            }
        }
        monitor::metric("flow_learn", json!({
            "kind":"evidence","reads":count,"changed":changed,"missing":missing,"failed":failed
        }));
        for result in results { s.history.record(result); }
    }

    pub(in crate::lyra::turn) async fn commit(&mut self, s: &Session) {
        let Some(mut lesson) = self.lesson.take() else { return };
        if let Some(reads) = lesson.reads.take() {
            if reads.next != lesson.task.files.len() { return; }
            lesson.record(reads.trial, reads.rendered);
        }
        if self.active.is_some() || lesson.steps.is_empty() || !ready(s)
            || Book::for_session(s).as_ref() != Some(&lesson.book) { return; }
        let Some(last) = s.history.items().last() else { return };
        if last["role"] != "assistant" || last["stopReason"] != "stop" { return; }
        let answer = text_content(&last["content"]);
        if answer.trim().is_empty() { return; }
        // A corrected exploration may contribute verified source locations,
        // never a replayable script or a direct answer from a failed turn.
        let trace = lesson.trace.finish(lesson.invalid);
        let places = if trace.is_none() && source::allowed(s) && lesson.candidate.is_none() && lesson.task.files.is_empty() {
            let cwd = s.cwd.clone();
            let summary = answer.clone();
            tokio::task::spawn_blocking(move || lesson.survey.finish(&cwd,&summary))
                .await.unwrap_or_default()
        } else { Vec::new() };
        if !ready(s) { return; }
        if lesson.invalid && !lesson.recovered {
            monitor::metric("flow_learn",json!({"kind":"skip","saved":false,"reason":"unrecovered"}));
            return;
        }
        if lesson.invalid || !places.is_empty() || trace.is_some() {
            lesson.candidate = None;
            lesson.output = None;
        }
        let count = places.len();
        let recovered = lesson.invalid;
        let verified = lesson.output.and_then(|(proof, rendered)|
            (rendered == answer && answer.len() <= 8192).then_some(proof));
        let bind = lesson.candidate.as_ref().is_some_and(|p| p.bind_files)
            || trace.as_ref().is_some_and(trace::Rule::bind_files);
        let follow_search = self.follow.as_ref().and_then(|f| f.feedback())
            .filter(|enabled| !enabled || !lesson.invalid);
        let asset = if trace.is_some() { "trace" } else if lesson.candidate.is_some() { "program" }
            else if count>0 { "evidence" } else { "steps" };
        let entry = Entry {
            id: uuid::Uuid::new_v4().to_string(), key: lesson.task.key,
            template: if bind { lesson.task.template } else { None },
            terms: lesson.task.terms, steps: lesson.steps, groups: lesson.groups,
            program: lesson.candidate, verified, places, trace, follow_search,
        };
        let saved = tokio::task::spawn_blocking(move || lesson.book.update(
            lesson.prior.as_deref(), Some(entry)
        )).await.ok().flatten().is_some();
        monitor::metric("flow_learn",
            json!({"kind":"commit","saved":saved,"asset":asset,"places":count,"recovered":recovered,"followSearch":follow_search}));
    }
}
