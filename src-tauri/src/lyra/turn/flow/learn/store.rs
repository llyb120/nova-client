//! One bounded local book per data root, canonical project and capability set.
//! Raw prompts, observations, tool results and final replies never go in it.
use super::*;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::fs::{self, OpenOptions};

const MAX_BOOK: u64 = 2 * 1024 * 1024;
const MAX_ENTRIES: usize = 64;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Book(PathBuf);

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Entry {
    pub id: String,
    pub key: String,
    pub template: Option<String>,
    pub terms: BTreeSet<String>,
    pub steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<Vec<String>>,
    pub program: Option<Program>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<trace::Rule>,
    // No paths, commands or prompt content. Only a verified producer →
    // read relationship in this workspace and tool capability scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_search: Option<bool>,
    pub verified: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<source::Place>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub(super) struct Program {
    pub code: String,
    // Bind a new request's paths or use a constant [null]. Never persist item data.
    pub bind_files: bool,
    pub permits: BTreeSet<String>,
    pub rules: BTreeMap<String, Value>,
}

impl Book {
    pub fn for_session(s: &Session) -> Option<Self> {
        let root = s.sessions_root.as_ref()?;
        let project = fs::canonicalize(&s.cwd).ok()?;
        let tools: BTreeSet<_> = s.tools.iter().map(|t| t.name).collect();
        let scope = hash(&json!([project, s.read_only, tools]).to_string());
        Some(Self(root.join(".flow-learn-v1").join(format!("{scope}.json"))))
    }

    fn read(&self) -> Option<Vec<Entry>> {
        let mut data = Vec::new();
        let file = match fs::File::open(&self.0) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
            Err(_) => return None,
        };
        file.take(MAX_BOOK + 1).read_to_end(&mut data).ok()?;
        if data.len() as u64 > MAX_BOOK { return None; }
        serde_json::from_slice(&data).ok()
    }

    pub fn lookup(&self, request: &Task) -> (Option<(Entry, bool)>,bool) {
        let entries = self.read().unwrap_or_default();
        let follow = entries.iter().rev().find_map(|e|e.follow_search).unwrap_or(false);
        (Self::matching(entries,request),follow)
    }

    fn matching(entries:Vec<Entry>,request:&Task) -> Option<(Entry, bool)> {
        if let Some(e) = entries.iter().rev().find(|e| e.key == request.key) {
            return Some((e.clone(), true));
        }
        if request.template.is_some() {
            let mut matches = entries.iter().rev().filter(|e| e.template == request.template);
            if let Some(first) = matches.next() {
                // Conflicting strategies for the same wording are never auto-selected.
                let code = |e: &Entry| e.program.as_ref().map(|p| hash(&p.code))
                    .or_else(|| e.trace.as_ref().map(|rule| hash(&json!(rule).to_string())));
                let expected = code(first);
                let unique = matches.all(|e| code(e) == expected);
                return Some((first.clone(), unique && expected.is_some()));
            }
        }
        // Lexical similarity only transfers tool names. It cannot authorize replay.
        entries.into_iter().filter_map(|e| {
            let both = e.terms.intersection(&request.terms).count();
            let score = 200 * both / (e.terms.len() + request.terms.len()).max(1);
            (both >= 4 && score >= 70).then_some((score, e))
        }).max_by_key(|(score, _)| *score).map(|(_, e)| (e, false))
    }

    // Compare-and-swap by revision. Never replace a newer repair from another session.
    pub fn update(&self, prior: Option<&str>, next: Option<Entry>) -> Option<()> {
        let dir = self.0.parent()?;
        fs::create_dir_all(dir).ok()?;
        let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true)
            .open(self.0.with_extension("lock")).ok()?;
        lock.try_lock().ok()?;
        let mut entries = self.read()?;
        if let Some(id) = prior {
            let pos = entries.iter().position(|e| e.id == id)?;
            entries.remove(pos);
        }
        if let Some(next) = next {
            if entries.iter().any(|e| e.key == next.key) { return None; }
            entries.push(next);
        }
        if entries.len() > MAX_ENTRIES { entries.drain(..entries.len() - MAX_ENTRIES); }
        let mut data = serde_json::to_vec(&entries).ok()?;
        while data.len() as u64 > MAX_BOOK && entries.len() > 1 {
            entries.remove(0);
            data = serde_json::to_vec(&entries).ok()?;
        }
        if data.len() as u64 > MAX_BOOK { return None; }
        let mut tmp = tempfile::NamedTempFile::new_in(dir).ok()?;
        tmp.write_all(&data).ok()?;
        tmp.as_file().sync_all().ok()?;
        tmp.persist(&self.0).ok()?;
        let _ = lock.unlock();
        Some(())
    }
}
