//! Optional Git metadata helpers for Vega text handoff.
//! Missing Git repos, remotes, branches, or commits are never errors.
use crate::gitwt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::Path};

type R<T> = Result<T, String>;

pub fn hash(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes.as_ref()))
}

pub fn field<'a>(v: &'a Value, key: &str) -> R<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("缺少字段 {key}"))
}

pub fn safe_text(s: &str) -> bool {
    !regex::Regex::new(r#"(?i)(PRIVATE KEY|(?:gh[pousr]_|sk-|vmcp_)[\w-]{12,}|(?:token|password|api[_-]?key|secret)["']?\s*[:=]\s*["']?\S{6,}|Bearer\s+\S{10,}|https?://[^/\s]+@)"#)
        .unwrap()
        .is_match(s)
}

fn oid(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Strip embedded HTTP credentials and query/fragment from a remote URL.
pub fn sanitize_repo_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 500 || trimmed.chars().any(char::is_control) {
        return None;
    }
    if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        let scheme = &trimmed[..trimmed.len() - rest.len()];
        let (host_part, tail) = rest.split_once('/').map_or((rest, ""), |(h, t)| (h, t));
        let clean_host = host_part.rsplit_once('@').map_or(host_part, |(_, h)| h);
        let clean_tail = tail.split(['?', '#']).next().unwrap_or(tail);
        if clean_host.is_empty() || clean_host.contains(char::is_whitespace) {
            return None;
        }
        return Some(if clean_tail.is_empty() {
            format!("{scheme}{clean_host}")
        } else {
            format!("{scheme}{clean_host}/{clean_tail}")
        });
    }
    if trimmed.starts_with("git@") && !trimmed.contains(char::is_whitespace) {
        return Some(trimmed.to_owned());
    }
    None
}

/// Sanitize either a Git remote URL or a short human-entered repo name (never a secret).
pub fn sanitize_repo_label(raw: &str) -> Option<String> {
    if let Some(url) = sanitize_repo_url(raw) {
        return Some(url);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 240
        || trimmed.chars().any(char::is_control)
        || !safe_text(trimmed)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Sanitize an optional branch name (strips leading `refs/heads/`).
pub fn sanitize_branch(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let trimmed = trimmed.strip_prefix("refs/heads/").unwrap_or(trimmed);
    if trimmed.is_empty()
        || trimmed.len() > 200
        || trimmed.chars().any(char::is_control)
        || trimmed.contains("..")
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Normalize a Git URL or repo label into a comparable key for convenience project matching.
pub fn normalize_repo_key(raw: &str) -> String {
    let s = sanitize_repo_url(raw).unwrap_or_else(|| raw.trim().to_owned());
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .or_else(|| s.strip_prefix("git@"))
        .unwrap_or(&s);
    let normalized = if let Some((host, path)) = s.split_once(':') {
        if !host.contains('/') {
            format!("{host}/{path}")
        } else {
            s.to_owned()
        }
    } else {
        s.to_owned()
    };
    normalized
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .to_ascii_lowercase()
}

/// Best-effort read of Git repo, branch, and HEAD SHA for any local directory.
/// Non-Git directories simply return `{}`.
pub fn optional_context(path: &str) -> Value {
    let Ok(cwd) = gitwt::repo_root(path) else {
        return json!({});
    };
    let mut map = serde_json::Map::new();
    let repo = gitwt::run(&cwd, &["remote", "get-url", "origin"])
        .ok()
        .and_then(|u| sanitize_repo_url(&u))
        .or_else(|| {
            Path::new(&cwd)
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_owned)
        });
    if let Some(repo) = repo {
        map.insert("repo".into(), json!(repo));
    }
    let branch = gitwt::current_branch(&cwd);
    if let Some(clean) = sanitize_branch(&branch) {
        map.insert("ref".into(), json!(format!("refs/heads/{clean}")));
        map.insert("branch".into(), json!(clean));
    }
    if let Ok(head) = gitwt::run(&cwd, &["rev-parse", "--verify", "HEAD"]) {
        if oid(&head) {
            map.insert("sha".into(), json!(head));
        }
    }
    Value::Object(map)
}

/// Best-effort convenience match between a Vega task's optional repo string and local projects.
pub fn match_local_project(projects: &[String], repo: &str) -> Option<String> {
    let want = normalize_repo_key(repo);
    if want.is_empty() {
        return None;
    }
    let want_short = want.rsplit('/').next().unwrap_or(&want);
    let mut exact = BTreeSet::new();
    let mut by_name = BTreeSet::new();
    for p in projects.iter().take(30) {
        if !Path::new(p).is_dir() {
            continue;
        }
        let ctx = optional_context(p);
        if let Some(local_repo) = ctx["repo"].as_str() {
            let key = normalize_repo_key(local_repo);
            if key == want {
                exact.insert(p.clone());
                continue;
            }
            if key.rsplit('/').next() == Some(want_short) {
                by_name.insert(p.clone());
            }
        }
    }
    if exact.len() == 1 {
        return exact.into_iter().next();
    }
    if exact.is_empty() && by_name.len() == 1 {
        return by_name.into_iter().next();
    }
    None
}
