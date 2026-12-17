//! Learn is local to the scheduler. A hit reruns real reads through the same
//! checked Flow entry. No model call to classify a task or to write a memory.
mod store;
mod trial;

use super::*;
use crate::lyra::history::{now_ms, user_message};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use store::{Book, Entry, Program};
pub(super) use trial::Trial;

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
}

impl Task {
    fn from_user(msg: &Value) -> Option<Self> {
        let [part] = msg["content"].as_array()?.as_slice() else { return None };
        if msg["role"] != "user" || part["type"] != "text" { return None; }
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
        static PATHS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let paths = PATHS.get_or_init(|| regex::Regex::new(
            r"[a-zA-Z0-9_./-]+\.[a-zA-Z][a-zA-Z0-9]{0,11}"
        ).unwrap());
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
        Some(Self { key: hash(text), template, terms, files })
    }
}

pub(super) struct Lesson {
    book: Book,
    task: Task,
    prior: Option<String>,
    replay: Option<Program>,
    steps: Vec<String>,
    candidate: Option<Program>,
    output: Option<(String, String)>,
    invalid: bool,
}

impl Lesson {
    pub(super) fn start(&mut self, code: &str, items: &Value, passive: bool) -> Trial {
        Trial::new(&self.task, code, items, passive, self.replay.take())
    }

    pub(super) fn failed(&mut self) {
        self.invalid = true;
        self.candidate = None;
        self.output = None;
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
        self.record(trial, rendered);
    }

    pub(super) fn native(&mut self, s: &Session, call: &Call, result: &Value) {
        let (_, name, args) = call;
        if !tool_succeeded(name, result) {
            self.failed();
            return;
        }
        // Even a regular single-file Flow call can teach a parameterized read.
        if name == "read" && self.task.files.len() == 1 && args["path"] == self.task.files[0]
            && args.as_object().is_some_and(|obj| obj.len() == 1)
        {
            let code = "const r=await call('read',{path:item});if(!r.ok)throw Error('read');return r.text";
            let mut trial = self.start(code, &json!(self.task.files), true);
            let text = text_content(&result["content"]);
            let _ = trial.observe(s, name, args, Some(0));
            trial.receipt(Some(0), &text, true);
            self.record(trial, text);
        } else {
            self.candidate = None;
            self.output = None;
            if self.steps.len() < 16 { self.steps.push(name.clone()); }
        }
    }
}

fn ready(s: &Session) -> bool {
    enabled(&s.tools) && s.sessions_root.is_some() && s.max_tool_rounds.is_none()
        && !s.cancelled.load(Ordering::SeqCst) && s.steer.lock().unwrap().is_empty()
        && !s.agents.as_ref().is_some_and(|a| a.has_pending())
        && tools::pending_bash(&s.session_id).is_none()
}

impl State {
    pub(in crate::lyra::turn) async fn begin(&mut self, s: &mut Session, on_event: Sink<'_>) -> bool {
        if !ready(s) { return false; }
        let Some(task) = s.history.items().last().and_then(Task::from_user) else { return false };
        let Some(book) = Book::for_session(s) else { return false };
        let Ok((book, task, found)) = tokio::task::spawn_blocking(move || {
            let hit = book.lookup(&task);
            (book, task, hit)
        }).await else { return false };
        if !ready(s) { return false; }
        let mut lesson = Lesson {
            book, task, prior: None, replay: None, steps: vec![],
            candidate: None, output: None, invalid: false,
        };
        let Some((entry, matched)) = found else {
            self.lesson = Some(lesson);
            return false;
        };
        let exact = lesson.task.key == entry.key;
        if matched { lesson.prior = Some(entry.id); }
        let program = entry.program.filter(|p| matched && (exact || p.bind_files)
            && !lesson.task.files.is_empty() && !sensitive(&p.code) && !p.permits.is_empty());
        let Some(program) = program else {
            let names: Vec<_> = entry.steps.iter().take(16)
                .filter_map(|n| s.tools.iter().find(|t| t.name == n.as_str()).map(|t| t.name)).collect();
            if !names.is_empty() {
                s.history.record(user_message(&format!(
                    "[Flow Learn] 相似任务曾用 {}。仅供参考，按当前任务重新核验参数和授权。", names.join(" → ")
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
        for result in results { s.history.record(result); }
        if !ready(s) || self.active.is_some() { return false; }
        let Some(lesson) = &mut self.lesson else { return false };
        if lesson.invalid || lesson.candidate.is_none() {
            // Forget a broken revision once. A fresh successful Flow in this
            // same turn can take its place. No retry of the broken program.
            let book = lesson.book.clone();
            let prior = lesson.prior.take();
            if prior.is_some() {
                let _ = tokio::task::spawn_blocking(move || book.update(prior.as_deref(), None)).await;
            }
            lesson.steps.clear();
            lesson.invalid = false;
            return false;
        }
        let Some((proof, answer)) = &lesson.output else { return false };
        // Only the literal result of a previously verified computation may skip
        // summarization. Check all fresh input receipts as well as the output.
        if !exact || entry.verified.as_ref() != Some(proof) || !ready(s) { return false; }
        on_event(TurnEvent::MessageStart { model: "Flow Learn".into(), effort_only: false });
        on_event(TurnEvent::TextDelta(answer.clone()));
        s.history.record(json!({"role":"assistant","novaLearn":true,"stopReason":"stop",
            "content":[{"type":"text","text":answer}],"timestamp":now_ms()}));
        on_event(TurnEvent::AnswerBoundary);
        true
    }

    pub(in crate::lyra::turn) async fn commit(&mut self, s: &Session) {
        let Some(lesson) = self.lesson.take() else { return };
        if self.active.is_some() || lesson.invalid || lesson.steps.is_empty() || !ready(s)
            || Book::for_session(s).as_ref() != Some(&lesson.book) { return; }
        let Some(last) = s.history.items().last() else { return };
        if last["role"] != "assistant" || last["stopReason"] != "stop" { return; }
        let answer = text_content(&last["content"]);
        if answer.trim().is_empty() { return; }
        let verified = lesson.output.and_then(|(proof, rendered)|
            (rendered == answer && answer.len() <= 8192).then_some(proof));
        let bind = lesson.candidate.as_ref().is_some_and(|p| p.bind_files);
        let entry = Entry {
            id: uuid::Uuid::new_v4().to_string(), key: lesson.task.key,
            template: if bind { lesson.task.template } else { None },
            terms: lesson.task.terms, steps: lesson.steps, program: lesson.candidate, verified,
        };
        let _ = tokio::task::spawn_blocking(move || lesson.book.update(
            lesson.prior.as_deref(), Some(entry)
        )).await;
    }
}
