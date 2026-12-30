//! Only closed vocabularies and digests cross turns. A match never grants a capability.
use super::{
    evidence_text, hash, powershell, search, sensitive, source, text_content, tool_succeeded, Call,
    Session,
};
use crate::lyra::{history::now_ms, tools};
use crate::session_diagnostics::record_metric;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

mod decide;
mod facts;
use facts::{Fact, Observations};

const TTL: u64 = 30 * 86_400_000;
const MAX_BYTES: u64 = 256 * 1024;
const MAX_LESSONS: usize = 48;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum Stage {
    Changes,
    Merge,
    Locate,
    Inspect,
    Test,
    Build,
    Check,
}

impl Stage {
    fn describe(self) -> &'static str {
        match self {
            Self::Changes => "确认变更范围与基线",
            Self::Merge => "用 git show --remerge-diff 核对冲突解决差异",
            Self::Locate => "按符号一次检索关联位置，保留行号",
            Self::Inspect => "合批核对相关片段，已有上下文足够时跳过补读",
            Self::Test => "核对受影响范围的测试",
            Self::Build => "检查构建",
            Self::Check => "检查静态诊断",
        }
    }

    fn shell(command: &str) -> Option<Self> {
        let mut words = command.split_whitespace();
        let tool = words.next()?;
        let verb = words.next().unwrap_or("");
        match (tool, verb) {
            ("git", "show" | "diff" | "log" | "rev-list" | "status") => {
                Some(if words.any(|w| w == "--remerge-diff") {
                    Self::Merge
                } else {
                    Self::Changes
                })
            }
            ("rg" | "grep", _) => Some(Self::Locate),
            ("pytest" | "jest" | "vitest", _)
            | ("go" | "cargo" | "npm" | "pnpm" | "mvn" | "dotnet" | "gradle", "test") => {
                Some(Self::Test)
            }
            ("go" | "cargo" | "dotnet" | "gradle", "build") | ("mvn", "package") => {
                Some(Self::Build)
            }
            ("go", "vet") | ("cargo", "check" | "clippy") | ("eslint" | "ruff" | "mypy", _) => {
                Some(Self::Check)
            }
            _ => None,
        }
    }
}

fn paths() -> &'static regex::Regex {
    static PATHS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    PATHS.get_or_init(|| regex::Regex::new(r"[a-zA-Z0-9_./-]+\.[a-zA-Z][a-zA-Z0-9]{0,11}").unwrap())
}

// Tail hints belong to the current human request only. Never interpolate
// user prose, enqueue reads or bypass the explicit native batch proof.
const JSON_READ_HINT: &str = r#"[CTF·本次请求] 若目标是读取 JSON 顶层 path 所指文件，请首轮同批发出两次原生 read。第一项只传 JSON 相对路径，第二项只传 {"path":"$1.readJson.path","_after":[1]}。若已读过源，则直接用实际路径，禁止跨轮引用。"#;
const DIRECT_RESULT_HINT: &str = "查值、转写、拼接等机械步骤拿到结果就按指定格式输出，不重复核对。复杂问题正常分析。";

fn json_read_request(text: &str, lower: &str) -> bool {
    // The key is case sensitive. Neither a nested field nor a request
    // for just the literal path should suggest following the target.
    static KEY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?:^|[^a-zA-Z0-9_./])path(?:$|[^a-zA-Z0-9_./])").unwrap()
    });
    if !KEY.is_match(text) || !lower.contains(".json") {
        return false;
    }
    let mut files = paths().find_iter(lower).filter(|m| m.as_str().ends_with(".json"));
    let Some(file) = files.next() else { return false };
    if files.next().is_some()
        || !crate::lyra::read::bounded_workspace_path_allowed(file.as_str())
        || lower[..file.start()].ends_with(['@', '~', ':', '\\'])
        || lower[file.end()..].starts_with(['/', '\\'])
    {
        return false;
    }
    let excludes_follow = [
        "不跟随",
        "不要跟",
        "仅输出路径",
        "只输出路径",
        "路径本身",
        "without opening",
        "without reading",
        "literal path",
        "不要读",
        "不读",
        "别读",
        "不打开",
        "不要打开",
        "禁止",
        "仅看",
        "仅返回路径",
        "只返回路径",
        "未知",
        "嵌套",
        "do not",
        "don't",
        "unknown",
        "nested",
        "path only",
        "ctf_flow",
    ];
    let follows_target = [
        "指向",
        "所指",
        "引用的文件",
        "指的文件",
        "pointed",
        "points to",
        "referenced by",
        "file named by",
        "file at",
    ];
    !excludes_follow.iter().any(|s| lower.contains(s))
        && follows_target.iter().any(|s| lower.contains(s))
}

pub(in crate::lyra::turn) fn hint_read_request(s: &Session, input: &mut Value) {
    use crate::lyra::turn::{advisor_context, advisor_gate};

    if !s.ctf_enabled
        || !source::allowed(s)
        || advisor_gate::protected(s)
        || input["role"] != "user"
        || advisor_context::host_event(Some(input))
        || input["hostAdvisorInput"]["attachmentsMissing"] == true
        || !matches!(input["content"].as_array().map(Vec::as_slice), Some([part])
            if part["type"] == "text" && part.get("novaAttachment").is_none())
    {
        return;
    }
    let text = advisor_context::raw_user(Some(input));
    if text.len() > 4096 || !paths().is_match(&text) || sensitive(&text) {
        return;
    }
    let lower = text.to_ascii_lowercase();
    let pointer = json_read_request(&text, &lower);
    let direct = [
        "只回复",
        "只返回",
        "只输出",
        "仅返回",
        "仅输出",
        "仅回复",
        "return just",
        "return only",
        "output only",
        "reply only",
    ]
    .iter()
    .any(|word| lower.contains(word));
    if pointer || direct {
        let mut tail = input["dynamicPromptAfter"].as_str().unwrap_or("").to_owned();
        if pointer {
            tail.push('\n');
            tail.push_str(JSON_READ_HINT);
        }
        // For a bound read, the specific instruction replaces the
        // general one. Don't ask the model to reconcile two plans.
        if direct && pointer {
            tail.push_str("取得目标后按要求直接作答。");
        } else if direct {
            tail.push('\n');
            tail.push_str(DIRECT_RESULT_HINT);
        }
        input["dynamicPromptAfter"] = json!(tail);
    }
}

// An explicit file or an instruction narrowing the scope rules out extra reads.
fn allows_search_context(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let scoped = paths().is_match(text)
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
    !scoped
}

// Normalize the object out of the request. Unknown intents retain hashed
// terms for similarity instead of requiring a predefined kind of task.
fn features(text: &str) -> BTreeSet<String> {
    let text = paths().replace_all(text, " ").to_lowercase();
    let mut terms = crate::tool_experience::terms(&text);
    let mut keys = BTreeSet::new();
    for (tag, words) in [
        ("review", &["审核", "审查", "评审", "review", "audit"][..]),
        (
            "change",
            &["合并", "提交", "改动", "变更", "merge", "commit", "diff"][..],
        ),
        ("repair", &["修复", "修正", "修理", "fix", "repair"][..]),
        (
            "locate",
            &[
                "定位",
                "查找",
                "查找一下",
                "排查",
                "查下",
                "locate",
                "find",
                "trace",
            ][..],
        ),
        (
            "verify",
            &["验证", "检查", "测试", "verify", "check", "test"][..],
        ),
    ] {
        if words.iter().any(|w| terms.contains(*w)) {
            keys.insert(hash(tag));
            for word in words {
                terms.remove(*word);
            }
        }
    }
    keys.extend(
        terms
            .iter()
            .filter(|w| {
                !matches!(
                    w.as_str(),
                    "一下" | "刚刚" | "帮我" | "please" | "the" | "and" | "这个"
                )
            })
            .take(20)
            .map(|t| hash(t)),
    );
    keys
}

#[derive(Default, Serialize, Deserialize)]
struct Lesson {
    at: u64,
    session: String,
    rounds: usize,
    links: BTreeSet<String>,
    terms: BTreeSet<String>,
    steps: Vec<Stage>,
    facts: BTreeSet<(Fact, String)>,
    cleared: BTreeSet<(Fact, String)>,
    // Verified source-directory -> package validation, no stored paths.
    packages: BTreeSet<String>,
    // Only a verified manual follow-up promotes a search relationship.
    followed: bool,
}

impl Lesson {
    fn record(&mut self, step: Stage) {
        // Keep first successful occurrences in observed order, not enum order.
        if !self.steps.contains(&step) {
            self.steps.push(step);
        }
    }

    fn relevant(&self, terms: &BTreeSet<String>) -> bool {
        let both = self.terms.intersection(terms).count();
        let shared_intents = ["review", "change", "repair", "locate", "verify"]
            .iter()
            .filter(|t| {
                let k = hash(t);
                self.terms.contains(&k) && terms.contains(&k)
            })
            .count();
        both >= 2 && (shared_intents >= 2 || both * 4 >= self.terms.len() + terms.len())
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Library(Vec<Lesson>);

impl Library {
    // Lock a stable sidecar: atomic replacement changes the file identity.
    fn acquire(path: &Path, shared: bool) -> Option<fs::File> {
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))
            .ok()?;
        // A child being launched concurrently can inherit an open file
        // description until exec. Explicitly release the advisory lock, even
        // on corrupt input, and tolerate short contention between sessions.
        for attempt in 0..=5 {
            let attempt_lock = if shared {
                lock.try_lock_shared()
            } else {
                lock.try_lock()
            };
            match attempt_lock {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if attempt < 5 => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Err(_) => return None,
            }
        }
        Some(lock)
    }

    fn read(path: &Path) -> Option<Self> {
        // No locks, files or directories to create on the cold path.
        if !path.try_exists().ok()? {
            return Some(Self::default());
        }
        let lock = Self::acquire(path, true)?;
        let book = Self::read_locked(path);
        let _ = lock.unlock();
        book
    }

    fn read_locked(path: &Path) -> Option<Self> {
        let mut bytes = Vec::new();
        match fs::File::open(path) {
            Ok(f) => {
                f.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Self::default()),
            Err(_) => return None,
        }
        if bytes.len() as u64 > MAX_BYTES {
            return None;
        }
        let mut book: Self = serde_json::from_slice(&bytes).ok()?;
        let now = now_ms();
        book.0
            .retain(|l| l.at <= now && now - l.at < TTL && l.steps.len() <= 7);
        Some(book)
    }

    fn append(path: &Path, entry: Lesson) -> Option<()> {
        let dir = path.parent()?;
        fs::create_dir_all(dir).ok()?;
        let lock = Self::acquire(path, false)?;
        let saved = Self::replace(dir, path, entry);
        let _ = lock.unlock();
        saved
    }

    fn replace(dir: &Path, path: &Path, entry: Lesson) -> Option<()> {
        let mut book = Self::read_locked(path)?;
        book.0.push(entry);
        let remove = book.0.len().saturating_sub(MAX_LESSONS);
        book.0.drain(..remove);
        let mut bytes = serde_json::to_vec(&book).ok()?;
        while bytes.len() as u64 > MAX_BYTES {
            if book.0.len() <= 1 {
                return None;
            }
            book.0.remove(0);
            bytes = serde_json::to_vec(&book).ok()?;
        }
        let mut tmp = tempfile::NamedTempFile::new_in(dir).ok()?;
        tmp.write_all(&bytes).ok()?;
        // A scanner outside Nova may temporarily hold a Windows handle
        // without FILE_SHARE_DELETE. Retry the same temp file under lock.
        for attempt in 0..=4 {
            match tmp.persist(path) {
                Ok(_) => return Some(()),
                Err(e)
                    if cfg!(windows)
                        && attempt < 4
                        && matches!(e.error.raw_os_error(), Some(5 | 32 | 33)) =>
                {
                    tmp = e.file;
                    std::thread::sleep(std::time::Duration::from_millis(2 << attempt));
                }
                Err(_) => return None,
            }
        }
        None
    }

    // Require independent corroboration before a file association can
    // break a tie. Digests cannot be turned into new read targets.
    fn stable_links(&self) -> BTreeSet<String> {
        let mut owners = BTreeMap::new();
        let mut corroborated = BTreeSet::new();
        for lesson in &self.0 {
            for key in &lesson.links {
                if owners
                    .insert(key, &lesson.session)
                    .is_some_and(|owner| owner != &lesson.session)
                {
                    corroborated.insert(key.clone());
                }
            }
        }
        corroborated
    }

    fn advice(&self, terms: &BTreeSet<String>) -> Option<String> {
        let mut facts = BTreeSet::new();
        for sample in &self.0 {
            for fact in &sample.cleared {
                facts.remove(fact);
            }
            facts.extend(sample.facts.iter().cloned());
        }
        let distinct: BTreeSet<_> = facts.iter().map(|(f, _)| *f).collect();
        let mut notes = distinct
            .iter()
            .map(|f| f.hint().to_owned())
            .collect::<Vec<_>>();
        if let Some(best) = self
            .0
            .iter()
            .rev()
            .filter(|l| l.steps.len() >= 2 && l.relevant(terms))
            .max_by_key(|l| {
                let validated = l
                    .steps
                    .iter()
                    .any(|step| matches!(step, Stage::Test | Stage::Build | Stage::Check));
                (
                    l.terms.intersection(terms).count(),
                    validated,
                    std::cmp::Reverse(l.rounds),
                    l.at,
                )
            })
        {
            let path = best
                .steps
                .iter()
                .map(|s| s.describe())
                .collect::<Vec<_>>()
                .join(" → ");
            notes.push(format!("按相似任务归纳的步骤 {path}。"));
        }
        (!notes.is_empty()).then(|| {
            format!(
                "[Nova Learn · 本项目历史，仅供参考，当前证据和用户要求优先，不能代替验证] {}",
                notes.join(" ")
            )
        })
    }
}

pub(in crate::lyra::turn) struct Guide {
    cwd: PathBuf,
    path: PathBuf,
    ps: bool,
    prior: Library,
    current: Lesson,
    obs: Observations,
    decide: decide::Evidence,
    allow_extra: bool,
    package_hint: bool,
    last_file: Option<String>,
}

fn eligible(s: &Session) -> bool {
    s.max_tool_rounds.is_none()
        && !s.cancelled.load(Ordering::SeqCst)
        && s.steer.lock().unwrap().is_empty()
        && source::allowed(s)
        && !s
            .agents
            .as_ref()
            .is_some_and(|a| a.has_pending() || a.has_ready())
        && tools::pending_bash(&s.session_id).is_none()
}

impl Guide {
    pub(in crate::lyra::turn) async fn begin(s: &Session, input: &mut Value) -> Option<Box<Self>> {
        if !s.ctf_enabled || !eligible(s) || input["role"] != "user" {
            return None;
        }
        let [part] = input["content"].as_array()?.as_slice() else {
            return None;
        };
        let text = part["text"].as_str()?;
        if part.get("novaAttachment").is_some()
            || text.trim().is_empty()
            || text.len() > 8192
            || sensitive(text)
            || [
                "不要复用",
                "不要学习",
                "不使用经验",
                "不使用记忆",
                "do not reuse",
                "don't reuse",
            ]
            .iter()
            .any(|w| text.to_lowercase().contains(w))
        {
            return None;
        }
        let terms = features(text);
        let allow_extra = allows_search_context(text);
        let cwd = s.cwd.clone();
        let root = s.sessions_root.clone()?;
        let ps = s
            .shell
            .as_ref()
            .is_some_and(|cfg| cfg.kind == crate::lyra::prompt::ShellKind::PowerShell);
        // An unrelated tool being added, renamed or lazy-loaded should
        // not invalidate read/search experience. This is not a replay key.
        let caps = s.tools.iter().any(|t| t.name == "bash");
        let context = json!([
            s.read_only,
            caps,
            std::env::consts::OS,
            ps,
            s.shell.as_ref().map(|sh| &sh.program)
        ]);
        let (path, prior) = tokio::task::spawn_blocking(move || {
            let scope = hash(&json!([fs::canonicalize(cwd).ok()?, context]).to_string());
            let path = root
                .join(".scheduler-guide-v1")
                .join(format!("{scope}.json"));
            let prior = Library::read(&path)?;
            Some((path, prior))
        })
        .await
        .ok()??;
        if !eligible(s) {
            return None;
        }
        let advice = prior.advice(&terms);
        record_metric(
            "scheduler_recall",
            json!({"mode":"ctf",
            "lessons":prior.0.len(), "hint":advice.is_some()}),
        );
        if let Some(hint) = advice {
            // Snapshot only on the newly appended user event. No changes to
            // system, schemas, previous messages or previous prompt tails.
            let before = input["dynamicPromptAfter"].as_str().unwrap_or("");
            input["dynamicPromptAfter"] = json!(format!("{before}\n{hint}"));
        }
        let decide = decide::Evidence::new(prior.stable_links());
        Some(Box::new(Self {
            cwd: s.cwd.clone(),
            path,
            ps,
            prior,
            current: Lesson {
                session: hash(&s.session_id),
                terms,
                ..Default::default()
            },
            obs: Default::default(),
            last_file: None,
            decide,
            allow_extra,
            package_hint: false,
        }))
    }

    pub(in crate::lyra::turn) async fn observe(
        &mut self,
        s: &Session,
        calls: &[Call],
        results: &mut [Value],
        extra: bool,
    ) {
        if self.cwd != s.cwd || !eligible(s) || calls.len() != results.len() {
            return;
        }
        self.current.rounds += 1;
        let mut package = None;
        for ((_, name, args), result) in calls.iter().zip(results.iter()) {
            let ok = tool_succeeded(name, result);
            match name.as_str() {
                "bash" if result["details"]["exitCode"].is_i64() => {
                    let Some(cmd) = args["command"]
                        .as_str()
                        .filter(|c| c.len() <= 4096 && !sensitive(c))
                    else {
                        continue;
                    };
                    if self.ps && result["details"].get("ctfSections").is_some() {
                        if let Some(parts) = powershell::observations(cmd, result) {
                            record_metric(
                                "scheduler_segments",
                                json!({"steps":parts.len(),
                                "failed":parts.iter().filter(|(_,status,_)|*status!=0).count()}),
                            );
                            for (part, status, body) in parts {
                                self.obs.framed(
                                    &mut self.current,
                                    part,
                                    status == 0,
                                    &Value::String(body),
                                );
                            }
                        }
                    } else if let Some(producer) = self
                        .ps
                        .then(|| powershell::reported_producer(cmd))
                        .flatten()
                    {
                        self.obs
                            .framed(&mut self.current, producer, ok, &result["content"]);
                    } else {
                        self.obs
                            .shell(&mut self.current, cmd, ok, &result["content"]);
                    }
                }
                "polaris" if ok => self.current.record(Stage::Locate),
                "read" if ok => {
                    let Some(path) = args["path"]
                        .as_str()
                        .and_then(|p| source::relative(&s.cwd, p))
                    else {
                        continue;
                    };
                    self.current.record(Stage::Inspect);
                    self.obs.opened(&mut self.current, &path);
                    if let Some(previous) = self.last_file.replace(path.clone()) {
                        if previous != path && self.current.links.len() < 20 {
                            self.current.links.insert(decide::edge(&previous, &path));
                        }
                    }
                    if let Some((dir, _)) = path.rsplit_once('/') {
                        let key = hash(dir);
                        if self
                            .prior
                            .0
                            .iter()
                            .any(|sample| sample.packages.contains(&key))
                        {
                            package = Some(dir.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
        if !extra || results.is_empty() {
            return;
        }
        if let Some(dir) = package.filter(|_| !self.package_hint) {
            self.package_hint = true;
            results.last_mut().unwrap()["builtinSkillHints"]["learn_package"] = json!(format!(
                "本项目曾单包验证过 go test ./{dir}，按当前变更核对目标和跨包影响，不能代替完整验证。"
            ));
            record_metric("scheduler_recall", json!({"kind":"package"}));
        }
        if self.allow_extra {
            let promoted = self.prior.0.iter().rev().take(8).any(|l| l.followed);
            self.current.followed |= self
                .decide
                .observe(s, calls, results, self.ps, promoted)
                .await;
        }
    }

    pub(in crate::lyra::turn) async fn commit(mut self: Box<Self>, s: &Session) {
        if self.cwd != s.cwd || !eligible(s) {
            return;
        }
        let entry = &mut self.current;
        entry
            .cleared
            .retain(|key| self.prior.0.iter().any(|l| l.facts.contains(key)));
        if entry.steps.len() < 2
            && entry.facts.is_empty()
            && entry.cleared.is_empty()
            && entry.packages.is_empty()
            && entry.links.is_empty()
            && !entry.followed
        {
            return;
        }
        entry.at = now_ms();
        let mut metric = json!({"mode":"ctf", "stages":entry.steps.len(),"rounds":entry.rounds,"links":entry.links.len(),
            "facts":entry.facts.len(),"cleared":entry.cleared.len(),"packages":entry.packages.len(),"followed":entry.followed});
        metric["saved"] = json!(matches!(
            tokio::task::spawn_blocking(move || Library::append(&self.path, self.current)).await,
            Ok(Some(()))
        ));
        record_metric("scheduler_learn", metric);
    }
}

#[cfg(test)]
mod tests;
