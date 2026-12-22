//! Prefetch source paths from literals and exact, already indexed functions. No commands, network, recursive searches,
//! tool events or prompt injection. Nothing is returned until an authorized read.
use super::overlap::Meter;
use super::*;
use crate::lyra::read::{self, Prediction};

type Task = tokio::task::JoinHandle<Option<Prediction>>;

#[derive(Default)]
pub(super) struct Paths {
    word: String,
    ignore: bool,
    symbol_lookups: u8,
    tasks: HashMap<String, Task>,
}
impl Drop for Paths {
    fn drop(&mut self) {
        for task in self.tasks.values() {
            task.abort();
        }
    }
}
fn source_path(word: &str) -> Option<&str> {
    let path = word.strip_prefix("./").unwrap_or(word);
    if !read::interleaved_path_allowed(path)
        || path.starts_with(['@', '~', '-'])
        || !path.contains('/')
            && !matches!(
                path,
                "Cargo.toml" | "package.json" | "tsconfig.json" | "README.md"
            )
    {
        return None;
    }
    matches!(
        path.rsplit_once('.')?.1,
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "css"
            | "html"
            | "vue"
            | "svelte"
            | "go"
            | "py"
            | "java"
            | "kt"
            | "swift"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "cs"
            | "rb"
            | "php"
            | "md"
            | "toml"
            | "json"
    )
    .then_some(path)
}
impl Paths {
    pub(super) fn observe(&mut self, delta: &str, cwd: &Path, meter: &Meter) {
        for ch in delta.chars() {
            if self.tasks.len() >= 4 {
                return;
            }
            if ch.is_ascii_alphanumeric()
                || matches!(ch, '/' | '_' | '-' | '.' | '@' | '~' | '\\' | ':')
            {
                if self.word.len() < 240 {
                    self.word.push(ch);
                } else {
                    self.ignore = true;
                }
                continue;
            }
            if !self.ignore && !self.word.is_empty() {
                let word = self.word.trim_end_matches('.');
                let literal = match word.rsplit_once(':') {
                    Some((path, line))
                        if !line.is_empty() && line.bytes().all(|c| c.is_ascii_digit()) =>
                    {
                        path
                    }
                    _ => word,
                };
                let function = if self.symbol_lookups < 4
                    && matches!(ch, '(' | '`')
                    && word.len() >= 5
                    && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    self.symbol_lookups += 1;
                    crate::nova_tools_native::context::cached_function_file(cwd, word)
                } else {
                    None
                };
                if let Some(path) = source_path(function.as_deref().unwrap_or(literal)) {
                    if !self.tasks.contains_key(path) && meter.predict() {
                        let root = cwd.to_path_buf();
                        let input = path.to_string();
                        let m = meter.clone();
                        self.tasks.insert(
                            path.into(),
                            tokio::task::spawn_blocking(move || {
                                let _work = m.work();
                                read::predict(&root, &input)
                            }),
                        );
                    }
                }
            }
            self.word.clear();
            self.ignore = false;
        }
    }
    pub(super) fn take(&mut self, args: &Value) -> Option<Task> {
        let raw = args.get("path")?.as_str()?;
        self.tasks.remove(raw.strip_prefix("./").unwrap_or(raw))
    }
}

pub(super) async fn reuse(task: Task, cwd: &Path, args: &Value, ctf: bool) -> Option<ToolOutcome> {
    let raw = args["path"].as_str()?;
    let path = raw.strip_prefix("./").unwrap_or(raw).to_string();
    let root = cwd.to_path_buf();
    let ranges = if ctf {
        crate::lyra::tools::parse_ctf_read_ranges(args).ok()?
    } else {
        None
    };
    let line = |key: &str| args[key].as_u64().and_then(|n| usize::try_from(n).ok());
    let (offset, limit) = (line("offset"), line("limit"));
    let prediction = task.await.ok()??;
    let content = tokio::task::spawn_blocking(move || {
        prediction.render(&root, &path, offset, limit, ranges.as_deref())
    })
    .await
    .ok()??;
    Some(ToolOutcome {
        content,
        details: None,
        is_error: false,
    })
}
