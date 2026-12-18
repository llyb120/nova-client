//! Project-local paths and validated Polaris manifests for CTF.
use super::{sensitive, Session};
use std::{collections::BTreeMap, path::Path};

const MAX_FILES: usize = 24;
type Ranges = BTreeMap<String, Vec<(usize, usize)>>;

fn supported(path: &str) -> bool {
    !sensitive(path)
        && path.len() <= 240
        && path.split('/').all(|p| {
            !p.is_empty()
                && !p.starts_with('.')
                && p.chars().all(|c| c.is_alphanumeric() || "_-. ".contains(c))
        })
        && matches!(
            path.rsplit('.').next(),
            Some(
                "rs" | "ts"
                    | "tsx"
                    | "js"
                    | "jsx"
                    | "mjs"
                    | "py"
                    | "go"
                    | "java"
                    | "kt"
                    | "cs"
                    | "vue"
                    | "md"
                    | "mdx"
                    | "txt"
                    | "csv"
                    | "tsv"
                    | "json"
                    | "jsonl"
                    | "yaml"
                    | "yml"
                    | "toml"
                    | "xml"
                    | "log"
                    | "html"
                    | "sql"
                    | "rst"
            )
        )
}

// Normalize paths from native read as well as the current project's Polaris
// manifest. Never parse free-form prose or generated code as a file list.
pub(super) fn relative(cwd: &Path, raw: &str) -> Option<String> {
    let path = Path::new(raw);
    let relative = if path.is_absolute() {
        path.strip_prefix(cwd).ok()?
    } else {
        path
    };
    let path = relative.to_str()?.replace('\\', "/");
    supported(&path).then_some(path)
}

pub(super) fn manifest(cwd: &Path, text: &str) -> Ranges {
    let mut ranges = Ranges::new();
    let mut lines = text.lines();
    if !lines.by_ref().take(12).any(|l| l.starts_with("文件清单（")) {
        return ranges;
    }
    for line in lines.take(MAX_FILES) {
        let Some(row) = line.strip_prefix("- ") else {
            break;
        };
        let Some((file, raw)) = row.split_once(": ") else {
            continue;
        };
        let Some(path) = relative(cwd, file) else {
            continue;
        };
        for range in raw.split(',').take(16) {
            let Some((a, b)) = range.trim().split_once('-') else {
                continue;
            };
            if let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>()) {
                if a > 0 && b >= a {
                    ranges.entry(path.clone()).or_default().push((a, b));
                }
            }
        }
    }
    ranges
}

pub(super) fn allowed(s: &Session) -> bool {
    s.tools.iter().any(|tool| tool.name == "read")
}
