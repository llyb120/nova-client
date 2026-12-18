//! Fold duplicate text only in the model's current prompt. Canonical history,
//! UI receipts and tool payloads always retain the full result.
use super::{source, Digest, Sha256};
use crate::lyra::context::FrozenFolds;
use crate::lyra::history::split_acp_tag;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const MAX_FOLDS: usize = 512;
const MAX_SPANS: usize = 64;
const INDEX_BYTES: usize = 2 * 1024 * 1024;

type Evidence = BTreeMap<String, BTreeMap<usize, String>>;

fn numbered(line: &str) -> Option<(usize, &str)> {
    let (number, text) = line.split_once('|')?;
    Some((number.parse().ok()?, text))
}

fn remember(seen: &mut Evidence, path: &str, start: usize, text: &str) {
    let rows = seen.entry(path.to_owned()).or_default();
    for (i, line) in text.lines().enumerate() {
        let Some((n, body)) = numbered(line) else {
            break;
        };
        if n != start.saturating_add(i) {
            break;
        }
        rows.insert(n, body.to_owned());
    }
}

// A Polaris response is evidence even when Learn has never seen this task.
// Require a host manifest and an exact header for a complete source block.
// Never interpret Markdown headings embedded inside source as new sources.
fn remember_search(seen: &mut Evidence, cwd: &Path, text: &str) {
    let ranges = source::manifest(cwd, text);
    if ranges.is_empty() {
        return;
    }
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let Some((path, span)) = line.strip_prefix("## ").and_then(|l| l.rsplit_once(':')) else {
            continue;
        };
        let Some((a, b)) = span.split_once('-') else {
            continue;
        };
        let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>()) else {
            continue;
        };
        if a == 0 || b < a || b - a >= 8192 {
            return;
        }
        let Some(path) = source::relative(cwd, path) else {
            return;
        };
        if !ranges.get(&path).is_some_and(|v| v.contains(&(a, b))) {
            return;
        }
        let block: Vec<_> = lines.by_ref().take(b - a + 1).collect();
        if block.len() != b - a + 1 {
            return;
        }
        let rows = seen.entry(path).or_default();
        rows.extend(
            block
                .into_iter()
                .enumerate()
                .map(|(i, body)| (a + i, body.to_owned())),
        );
    }
}

// Replace only exact runs, keeping changed rows in place. A changed line,
// missing source, or unrecognized tool format can never be suppressed.
fn plan(text: &str, cwd: &Path, path: Option<&str>, seen: &Evidence) -> Vec<[usize; 4]> {
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let mut spans = Vec::new();
    let mut offset = 0;
    let mut file = path.map(str::to_owned);
    let mut plain = None;
    let mut i = 0;
    while i < lines.len() {
        if path.is_none() && plain.is_none() {
            if let Some(header) = lines[i].trim_end().strip_prefix("## ") {
                file = None;
                if let Some((raw, range)) = header.rsplit_once(':') {
                    if let Some((a, b)) = range.split_once('-') {
                        if let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>()) {
                            if a > 0 && a <= b && b - a < lines.len() {
                                file = source::relative(cwd, raw);
                                plain = Some((a, b));
                            }
                        }
                    } else if range.parse::<usize>().is_ok() {
                        file = source::relative(cwd, raw);
                    }
                }
                offset += lines[i].len();
                i += 1;
                continue;
            }
        }
        let Some(rows) = file.as_ref().and_then(|p| seen.get(p)) else {
            // Skip whole unrecognized sections, including Markdown headings within them.
            let n = plain
                .take()
                .map_or(1, |(a, b)| b - a + 1)
                .min(lines.len() - i);
            offset += lines[i..i + n].iter().map(|s| s.len()).sum::<usize>();
            i += n;
            continue;
        };
        let at = |j: usize| -> Option<usize> {
            let raw = *lines.get(j)?;
            let line = raw.strip_suffix('\n').unwrap_or(raw);
            let line = line.strip_suffix('\r').unwrap_or(line);
            let (n, body) = match plain {
                Some((first, last)) => {
                    let n = first.checked_add(j - i)?;
                    if n > last {
                        return None;
                    }
                    (n, line)
                }
                None => numbered(line)?,
            };
            (rows.get(&n)? == body).then_some(n)
        };
        let mut take = 1;
        if let Some(first) = at(i) {
            while first
                .checked_add(take)
                .is_some_and(|n| at(i + take) == Some(n))
            {
                take += 1;
            }
            let end = offset + lines[i..i + take].iter().map(|s| s.len()).sum::<usize>();
            let last = first + (take - 1);
            if end - offset > marker(first, last).len() {
                spans.push([offset, end, first, last]);
                if spans.len() == MAX_SPANS {
                    return spans;
                }
            }
            offset = end;
        } else {
            offset += lines[i].len();
        }
        i += take;
        if let Some((a, b)) = plain {
            if take > b - a {
                plain = None;
                file = None;
            } else {
                plain = Some((a + take, b));
            }
        }
    }
    spans
}

fn marker(first: usize, last: usize) -> String {
    format!("[CTF Learn] 第 {first}–{last} 行与上文同文件原文一致。\n")
}

// Persist offsets only. An invalid span cannot introduce arbitrary text,
// cross a UTF-8 boundary or suppress a partial receipt.
fn render(body: &str, spans: &[[usize; 4]]) -> Option<(String, usize)> {
    if spans.is_empty() || spans.len() > MAX_SPANS {
        return None;
    }
    let mut out = String::with_capacity(body.len());
    let (mut pos, mut count) = (0, 0);
    for &[start, end, first, last] in spans {
        out.push_str(body.get(pos..start)?);
        let raw = body.get(start..end)?;
        if last < first
            || last - first >= raw.len()
            || raw.lines().count() != last - first + 1
            || (start > 0 && !body.get(..start)?.ends_with('\n'))
            || (end < body.len() && !raw.ends_with('\n'))
        {
            return None;
        }
        out.push_str(&marker(first, last));
        count += last - first + 1;
        pos = end;
    }
    out.push_str(body.get(pos..)?);
    (out.len() < body.len()).then_some((out, count))
}

struct Part {
    msg: usize,
    part: usize,
    key: String,
    path: Option<String>,
    seed: Option<usize>,
    fresh: bool,
}

// A chain over actual visible receipts binds each plan to its source(s).
// Neither the current directory nor a later message is an input to an old key.
// Compaction/removal changes the chain, so stale references fall back to full text.
fn collect(messages: &[Value], fresh: &[Value]) -> (Vec<Part>, usize) {
    let mut new = BTreeSet::new();
    for receipt in fresh.iter().filter(|v| {
        v["role"] == "toolResult" && matches!(v["toolName"].as_str(), Some("read" | "polaris"))
    }) {
        if let Some(i) = messages.iter().rposition(|m| {
            m["role"] == "toolResult"
                && m["toolCallId"] == receipt["toolCallId"]
                && m["toolName"] == receipt["toolName"]
                && m["timestamp"] == receipt["timestamp"]
        }) {
            new.insert(i);
        }
    }
    let mut parts = Vec::new();
    let mut paths = BTreeMap::new();
    let mut chain = String::new();
    let mut start = 0;
    for (i, msg) in messages.iter().enumerate() {
        if msg["role"] == "user" || msg["toolName"] == "change_working_directory" {
            paths.clear();
            chain.clear();
            start = parts.len();
        }
        if msg["role"] == "assistant" {
            paths.clear();
            for call in msg["content"].as_array().into_iter().flatten() {
                if call["type"] == "toolCall" && call["name"] == "read" {
                    if let (Some(id), Some(path)) =
                        (call["id"].as_str(), call["arguments"]["path"].as_str())
                    {
                        paths.insert(id, path);
                    }
                }
            }
        }
        if msg["role"] != "toolResult" || msg["isError"] != false {
            continue;
        }
        let seed = msg["novaEvidence"]["line"].as_u64().map(|n| n as usize);
        let path = match msg["toolName"].as_str() {
            Some("read") => {
                let file = msg["novaEvidence"]["path"].as_str().or_else(|| {
                    msg["toolCallId"]
                        .as_str()
                        .and_then(|id| paths.get(id).copied())
                });
                let Some(file) = file else { continue };
                Some(file)
            }
            Some("polaris") => None,
            _ => continue,
        };
        for (j, item) in msg["content"].as_array().into_iter().flatten().enumerate() {
            let Some(text) = item["text"].as_str() else {
                continue;
            };
            let (_, body) = split_acp_tag(text);
            let mut digest = Sha256::new();
            digest.update(
                serde_json::to_vec(&(&chain, &msg["toolCallId"], &msg["timestamp"], path, seed, j))
                    .unwrap(),
            );
            digest.update(body.as_bytes());
            chain = format!("{:x}", digest.finalize());
            parts.push(Part {
                msg: i,
                part: j,
                key: chain.clone(),
                path: path.map(str::to_owned),
                seed,
                fresh: new.contains(&i),
            });
        }
    }
    (parts, start)
}

#[derive(Default)]
pub(in crate::lyra::turn) struct EvidenceView {
    indexed: Option<String>,
    seen: Evidence,
    used: usize,
}

impl EvidenceView {
    pub(in crate::lyra::turn) fn project(
        &mut self,
        cwd: &Path,
        messages: &mut [Value],
        fresh: &[Value],
        ledger: &mut FrozenFolds,
    ) {
        let (parts, start) = collect(messages, fresh);
        // Only extend the index for the current request. Rebuild from visible
        // sources if the previous endpoint was evicted, never from disk files.
        let next = self
            .indexed
            .as_ref()
            .and_then(|key| parts[start..].iter().rposition(|p| &p.key == key))
            .map(|i| start + i + 1)
            .unwrap_or_else(|| {
                *self = Self::default();
                start
            });
        let (mut lines, mut bytes, mut new_lines) = (0, 0, 0);
        for (index, p) in parts.iter().enumerate() {
            let value = &mut messages[p.msg]["content"][p.part]["text"];
            let (tag, body) = split_acp_tag(value.as_str().unwrap());
            let mut added = false;
            if index >= next {
                self.indexed = Some(p.key.clone());
                let path = p.path.as_deref().and_then(|raw| source::relative(cwd, raw));
                let supported = p.path.is_none() || path.is_some();
                if supported
                    && p.fresh
                    && p.seed.is_none()
                    && !self.seen.is_empty()
                    && ledger.len() < MAX_FOLDS
                    && !ledger.contains_key(&p.key)
                {
                    let spans = plan(body, cwd, path.as_deref(), &self.seen);
                    if !spans.is_empty() {
                        ledger.insert(p.key.clone(), spans);
                        added = true;
                    }
                }
                if supported && body.len() <= INDEX_BYTES - self.used {
                    self.used += body.len();
                    if let Some(file) = path {
                        if let Some(n) = p
                            .seed
                            .or_else(|| body.lines().next().and_then(numbered).map(|x| x.0))
                        {
                            remember(&mut self.seen, &file, n, body);
                        }
                    } else {
                        remember_search(&mut self.seen, cwd, body);
                    }
                }
            }
            if let Some((shorter, n)) = ledger.get(&p.key).and_then(|spans| render(body, spans)) {
                lines += n;
                bytes += body.len() - shorter.len();
                if added {
                    new_lines += n;
                }
                *value = Value::String(format!("{tag}{shorter}"));
            }
        }
        if lines > 0 {
            crate::session_diagnostics::record_metric(
                "ctf_projection",
                json!({
                    "lines":lines, "bytes":bytes, "newLines":new_lines
                }),
            );
        }
    }
}
