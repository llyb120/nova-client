//! Fold duplicate text only in the model's current prompt. Canonical history,
//! UI receipts, tool payloads and script input always retain the full result.
use super::*;
use crate::lyra::history::split_acp_tag;
use std::path::Path;

type Evidence = BTreeMap<String, BTreeMap<usize, String>>;

fn numbered(line: &str) -> Option<(usize, &str)> {
    let (number, text) = line.split_once('|')?;
    Some((number.parse().ok()?, text))
}

fn remember(seen: &mut Evidence, path: &str, start: usize, text: &str) {
    let rows = seen.entry(path.to_owned()).or_default();
    for (i, line) in text.lines().enumerate() {
        let Some((n,body)) = numbered(line) else { break };
        if n != start.saturating_add(i) { break; }
        rows.insert(n,body.to_owned());
    }
}

// A Polaris response is evidence even when Learn has never seen this task.
// Require a host manifest and an exact header for a complete source block.
// Never interpret Markdown headings embedded inside source as new sources.
fn remember_search(seen: &mut Evidence, cwd: &Path, text: &str) {
    let ranges = source::manifest(cwd, text);
    if ranges.is_empty() { return; }
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let Some((path, span)) = line.strip_prefix("## ").and_then(|l|l.rsplit_once(':')) else { continue };
        let Some((a,b)) = span.split_once('-') else { continue };
        let (Ok(a),Ok(b)) = (a.parse::<usize>(),b.parse::<usize>()) else { continue };
        if a == 0 || b < a || b-a >= 8192 { return; }
        let Some(path) = source::relative(cwd,path) else { return };
        if !ranges.get(&path).is_some_and(|v|v.contains(&(a,b))) { return; }
        let block: Vec<_> = lines.by_ref().take(b-a+1).collect();
        if block.len()!=b-a+1 { return; }
        let rows = seen.entry(path).or_default();
        rows.extend(block.into_iter().enumerate().map(|(i,body)|(a+i,body.to_owned())));
    }
}

// Replace only exact runs, keeping changed rows in place. A changed line,
// missing source, or unrecognized tool format can never be suppressed.
fn fold(text: &str, cwd: &Path, path: Option<&str>, seen: &Evidence) -> Option<(String,usize)> {
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let mut out = String::new();
    let mut folded = 0;
    let mut file = path.map(str::to_owned);
    let mut plain = None;
    let mut i = 0;
    while i < lines.len() {
        if path.is_none() && plain.is_none() {
            if let Some(header) = lines[i].trim_end().strip_prefix("## ") {
                file = None;
                if let Some((raw, range)) = header.rsplit_once(':') {
                    if let Some((a,b)) = range.split_once('-') {
                        if let (Ok(a),Ok(b)) = (a.parse::<usize>(),b.parse::<usize>()) {
                            if a > 0 && a <= b && b-a < lines.len() {
                                file = source::relative(cwd, raw);
                                plain = Some((a,b));
                            }
                        }
                    } else if range.parse::<usize>().is_ok() {
                        file = source::relative(cwd, raw);
                    }
                }
                out.push_str(lines[i]);
                i += 1;
                continue;
            }
        }
        let Some(rows) = file.as_ref().and_then(|p| seen.get(p)) else {
            // Skip whole unrecognized sections, including Markdown headings within them.
            let n = plain.take().map_or(1, |(a,b)| b-a+1).min(lines.len()-i);
            for row in &lines[i..i+n] { out.push_str(row); }
            i += n;
            continue;
        };
        let at = |j: usize| -> Option<usize> {
            let raw = *lines.get(j)?;
            let line = raw.strip_suffix('\n').unwrap_or(raw);
            let line = line.strip_suffix('\r').unwrap_or(line);
            let (n,body) = match plain {
                Some((first,last)) => {
                    let n = first.checked_add(j-i)?;
                    if n > last { return None; }
                    (n,line)
                }
                None => numbered(line)?,
            };
            (rows.get(&n)? == body).then_some(n)
        };
        let mut take = 1;
        if let Some(first) = at(i) {
            while first.checked_add(take).is_some_and(|n| at(i+take) == Some(n)) {
                take += 1;
            }
            let marker = format!("[Flow Learn] 第 {first}–{} 行与上文同文件原文一致。\n",first+(take-1));
            if lines[i..i+take].iter().map(|l|l.len()).sum::<usize>() > marker.len() {
                out.push_str(&marker);
                folded += take;
            } else {
                for row in &lines[i..i+take] { out.push_str(row); }
            }
        } else {
            out.push_str(lines[i]);
        }
        i += take;
        if let Some((a,b)) = plain {
            if take > b-a { plain = None; file = None; }
            else { plain = Some((a+take,b)); }
        }
    }
    (folded > 0).then_some((out,folded))
}

impl State {
    pub(in crate::lyra::turn) fn fold_evidence(&self, cwd: &Path, messages: &mut [Value]) {
        // Rebuild from the projected, visible evidence on every request. If
        // compaction has evicted the originals, the next copy stays in full.
        let mut remaining = 2 * 1024 * 1024usize;
        let mut seen = Evidence::new();
        let mut paths = BTreeMap::new();
        let (mut lines,mut bytes) = (0,0);
        for msg in messages {
            if msg["role"] == "user" || msg["toolName"] == "change_working_directory" {
                seen.clear();
                paths.clear();
                remaining = 2 * 1024 * 1024;
            }
            if msg["role"] == "assistant" {
                paths.clear();
                for part in msg["content"].as_array().into_iter().flatten() {
                    if part["type"] != "toolCall" || part["name"] != "read" { continue; }
                    if let (Some(id),Some(path)) = (part["id"].as_str(),part["arguments"]["path"].as_str()) {
                        if let Some(file) = source::relative(cwd,path) { paths.insert(id.to_owned(),file); }
                    }
                }
            }
            if msg["role"] != "toolResult" || msg["isError"] != false { continue; }
            if let (Some(path),Some(start)) = (msg["novaEvidence"]["path"].as_str(),msg["novaEvidence"]["line"].as_u64()) {
                if msg["toolName"] == "read" {
                    if let Some(body) = msg["content"][0]["text"].as_str() {
                        remember(&mut seen,path,start as usize,split_acp_tag(body).1);
                    }
                }
                continue;
            }
            let path = match msg["toolName"].as_str() {
                Some("read") => {
                    let Some(file) = msg["toolCallId"].as_str().and_then(|id| paths.get(id)) else { continue };
                    Some(file.as_str())
                }
                Some("polaris") => None,
                _ => continue,
            };
            for part in msg["content"].as_array_mut().into_iter().flatten() {
                let Some(text) = part["text"].as_str() else { continue };
                let (tag,body) = split_acp_tag(text);
                let replacement = if seen.is_empty() { None } else { fold(body,cwd,path,&seen) };
                if body.len() <= remaining {
                    remaining -= body.len();
                    if let Some(file) = path {
                        if let Some((n,_)) = body.lines().next().and_then(numbered) {
                            remember(&mut seen,file,n,body);
                        }
                    } else {
                        remember_search(&mut seen,cwd,body);
                    }
                }
                if let Some((shorter,n)) = replacement {
                    bytes += body.len()-shorter.len();
                    lines += n;
                    part["text"] = json!(format!("{tag}{shorter}"));
                }
            }
        }
        monitor::projection(lines,bytes);
        if lines > 0 {
            crate::session_diagnostics::record_metric("flow_projection",json!({
                "lines":lines, "bytes":bytes
            }));
        }
    }
}
