//! Optional, reversible prompt projection for archived shell logs.
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Arm {
    A,
    B,
    C,
}

pub(crate) fn arm() -> Arm {
    match std::env::var("NOVA_ACP_EXPERIMENT").as_deref() {
        Ok("B") => Arm::B,
        Ok("C") => Arm::C,
        _ => Arm::A,
    }
}

pub(crate) fn development_guide(arm: Arm, enabled: Option<&str>) -> &'static str {
    if arm != Arm::C || enabled != Some("1") {
        return "";
    }
    "
Repository edits: use three dependent rounds when safe under tool policy.
1. Get definition, caller and test fixture together. With shell-only access, make the FIRST call a single script combining basename resolution and exact-symbol searches with nearby lines (git grep -n -w -C4 with paths or globs). No directory guesses, whole-file dumps or separate scouting round. Fill only specific gaps.
2. Add regression and run only that test together. Check units and boundary expectations against the source.
3. Batch remaining edits and verification where permitted. Chain required tests, git diff --check and a scoped git diff -U1 with failure propagation. Inspect diagnostics before retrying. Only repeat for changes, incomplete evidence or transient failure. Never skip required checks."
}

static DIAGNOSTIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:error|exception|failed|fatal|panic|traceback|TS\d+|HTTP [45]\d\d)\b|错误|失败",
    )
    .unwrap()
});

fn head(s: &str, size: usize) -> &str {
    let mut i = size.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    &s[..i]
}

fn tail(s: &str, size: usize) -> &str {
    let mut i = s.len().saturating_sub(size);
    while !s.is_char_boundary(i) {
        i += 1;
    }
    &s[i..]
}

static DIGITS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[a-fA-F0-9]{6,}\b|[0-9]+").unwrap());

// Group only when exact diagnostics overflow. Keep original IDs in the two
// samples, and point to the archive for everything between them.
fn diagnostic_storm(raw: &str, path: &str, exit: i64) -> Option<String> {
    if exit == 0 {
        return None;
    }
    let mut groups = HashMap::<String, (usize, usize, usize)>::new();
    let mut rows = Vec::new();
    for (i, line) in raw.split('\n').enumerate() {
        if i >= 50000 {
            return None;
        }
        rows.push(line);
        if !DIAGNOSTIC.is_match(line) {
            continue;
        }
        if line.len() > 640 {
            return None;
        }
        let key = DIGITS.replace_all(line, "#").into_owned();
        if let Some(group) = groups.get_mut(&key) {
            group.1 = i;
            group.2 += 1;
        } else if groups.len() < 32 {
            groups.insert(key, (i, i, 1));
        } else {
            return None;
        }
    }
    if !groups.values().any(|x| x.2 >= 8) {
        return None;
    }
    let mut samples: Vec<_> = groups.into_values().collect();
    samples.sort_by_key(|x| x.0);
    let mut parts = vec![
        "[Partial log, diagnostics grouped by pattern. Read archive for other IDs.]".to_owned(),
    ];
    for (first, last, count) in samples {
        parts.push(format!(
            "L{} ({count} occurrences) {}",
            first + 1,
            rows[first]
        ));
        if first != last {
            parts.push(format!("L{} {}", last + 1, rows[last]));
        }
    }
    parts.extend([
        "[Head]".to_owned(),
        head(raw, 1600).to_owned(),
        "[Tail]".to_owned(),
        tail(raw, 1800).to_owned(),
        format!(
            "[exit={exit} / {} lines / read {path} for exact output]",
            rows.len()
        ),
    ]);
    let text = parts.join("\n");
    (text.len() <= 8192).then_some(text)
}

// Collapse only reconstructible runs. Preserve all other lines, including gaps.
// This successful log preview stays unchanged as the history grows.
fn counter_preview(raw: &str, path: &str) -> Option<String> {
    let mut lines = raw.split('\n').peekable();
    let mut count = 0;
    let mut removed = 0;
    let mut out = String::from("[Partial log, consecutive counters]");
    while let Some(line) = lines.next() {
        if line.len() > 2048 {
            return None;
        }
        count += 1;
        if count > 50000 {
            return None;
        }
        out.push('\n');
        out.push_str(line);
        if out.len() > 4096 {
            return None;
        }
        let Some((prefix, tail)) = line.rsplit_once(' ') else {
            continue;
        };
        if tail.len() > 9
            || DIAGNOSTIC.is_match(line)
            || prefix.contains(['\r', '\u{2028}', '\u{2029}'])
        {
            continue;
        }
        let Ok(first) = tail.parse::<u32>() else {
            continue;
        };
        if first.to_string() != tail {
            continue;
        }
        let mut run = 1;
        let mut last = line;
        while lines
            .peek()
            .is_some_and(|s| **s == format!("{prefix} {}", first + run))
        {
            run += 1;
            count += 1;
            if count > 50000 {
                return None;
            }
            last = lines.next()?;
        }
        if run >= 16 {
            removed += run - 2;
            out.push_str(&format!(
                "\n[… {} consecutive counters omitted …]\n{last}",
                run - 2
            ));
        } else {
            for j in 1..run {
                out.push_str(&format!("\n{prefix} {}", first + j));
            }
        }
    }
    if removed * 2 < count {
        return None;
    }
    out.push_str(&format!(
        "\n[exit=0 / {count} lines / read {path} for exact output]"
    ));
    (out.len() <= 4096).then_some(out)
}

// Keep every non-pass line and the complete spec footer. Only sample when
// counts and the process status agree. The full report remains recoverable.
pub(crate) fn test_report(raw: &str, exit: i64, arm: Arm) -> Option<String> {
    if arm != Arm::C
        || !(1536..=32768).contains(&raw.len())
        || !raw.contains("ℹ tests ")
        || !raw.contains("✔ ")
    {
        return None;
    }
    let body = sample_passing_rows(raw, exit)?;
    (body.len() + 1024 <= raw.len()).then_some(body)
}

fn sample_passing_rows(raw: &str, exit: i64) -> Option<String> {
    let rows: Vec<_> = raw.split('\n').collect();
    let summary = rows.iter().position(|s| s.starts_with("ℹ tests "))?;
    if summary < 8 {
        return None;
    }
    let count = |i: usize, label: &str| -> Option<usize> {
        let s = rows
            .get(summary + i)?
            .strip_prefix(&format!("ℹ {label} "))?;
        let s = s.strip_suffix('\r').unwrap_or(s);
        let n = s.parse::<usize>().ok()?;
        (n.to_string() == s).then_some(n)
    };
    static DURATION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^ℹ duration_ms [0-9]+(?:\.[0-9]+)?\r?$").unwrap());
    let passed = count(2, "pass")?;
    let failed = count(3, "fail")?;
    if passed < 8
        || (failed == 0) != (exit == 0)
        || count(0, "tests")? != passed.checked_add(failed)?
        || count(1, "suites")? != 0
        || count(4, "cancelled")? != 0
        || count(5, "skipped")? != 0
        || count(6, "todo")? != 0
        || !DURATION.is_match(rows.get(summary + 7)?)
        || rows[summary + 8..]
            .iter()
            .any(|line| line.starts_with("ℹ tests "))
        || rows[..summary]
            .iter()
            .filter(|line| line.starts_with("✖ "))
            .count()
            != failed
    {
        return None;
    }
    static PASS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^✔ [^\r\n\x{2028}\x{2029}]+ \([0-9]+(?:\.[0-9]+)?ms\)\r?$").unwrap()
    });
    let mut seen = 0;
    let kept: Vec<_> = rows
        .into_iter()
        .enumerate()
        .filter_map(|(i, line)| {
            if i < summary && PASS.is_match(line) {
                seen += 1;
                if seen > 1 && seen < passed {
                    return None;
                }
            }
            Some(line)
        })
        .collect();
    if seen != passed {
        return None;
    }
    Some(kept.join("\n"))
}

pub(crate) fn report_preview(body: &str, path: &str, exit: i64) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    let text = format!(
        "[Partial test report, only passing rows omitted. Failure details retained.]\n{body}\n[exit={exit} / full list of passed tests: {path}]"
    );
    (text.len() <= 8192).then_some(text)
}

pub(crate) fn preview(raw: &str, path: &str, exit: i64, arm: Arm) -> Option<String> {
    if arm == Arm::A || path.is_empty() || raw.len() <= 32768 || raw.len() > 2_000_000 {
        return None;
    }
    if arm == Arm::C && exit == 0 {
        if let Some(result) = counter_preview(raw, path) {
            return Some(result);
        }
    }
    let mut count = 0;
    struct Shape<'a> {
        first: usize,
        sample: String,
        count: usize,
        diagnostic: bool,
        last: usize,
        last_line: &'a str,
    }
    let mut shapes = HashMap::<String, Shape<'_>>::new();
    for line in raw.split('\n') {
        count += 1;
        if count > 50000 {
            return None;
        }
        let hit = DIAGNOSTIC.find(line);
        let (before, after) = line.split_at(hit.map_or(0, |m| m.start()));
        // Without a diagnostic anchor retain the complete line or keep the baseline.
        if hit.is_none() && line.len() > 2048 {
            return None;
        }
        let sample = if hit.is_none() || after.len() <= 480 {
            format!("{}{}", tail(before, 120), after)
        } else {
            format!(
                "{}{} […] {}",
                tail(before, 120),
                head(after, 320),
                tail(after, 152)
            )
        };
        // Normalize progress counters only. Distinct error IDs must remain exact.
        let key = if hit.is_some() {
            sample.clone()
        } else {
            DIGITS.replace_all(&sample, "#").into_owned()
        };
        if let Some(found) = shapes.get_mut(&key) {
            found.count += 1;
            found.last = count;
            found.last_line = line;
            continue;
        }
        if shapes.len() >= 128 {
            return diagnostic_storm(raw, path, exit);
        }
        shapes.insert(
            key,
            Shape {
                first: count,
                sample,
                count: 1,
                diagnostic: hit.is_some(),
                last: count,
                last_line: line,
            },
        );
    }
    let repetitive = shapes.values().any(|x| x.count * 2 >= count);
    if (count < 100 || !repetitive) && !shapes.values().any(|x| x.diagnostic) {
        return None;
    }
    // Small series may describe revisions. Keep both endpoints in source order.
    let mut selected = Vec::new();
    for x in shapes
        .into_values()
        .filter(|x| x.diagnostic || x.count <= 8)
    {
        if !x.diagnostic && x.count > 1 && x.last_line != x.sample {
            selected.push((x.last, x.last_line.to_owned()));
        }
        selected.push((x.first, x.sample));
    }
    selected.sort_by_key(|x| x.0);
    let mut parts = vec!["[Partial log, selected lines]".to_string()];
    parts.extend(selected.into_iter().map(|(i, s)| format!("L{i} {s}")));
    if parts[1..].join("\n").len() > 3800 {
        return diagnostic_storm(raw, path, exit);
    }
    parts.push("[Head]".into());
    parts.push(head(raw, 1600).into());
    parts.push("[Tail]".into());
    parts.push(tail(raw, 1800).into());
    parts.push(format!(
        "[exit={exit} / {count} lines / read {path} for exact output]"
    ));
    let text = parts.join("\n");
    (text.len() <= 8192).then_some(text)
}

pub(super) fn profitable(saved: usize, suffix: usize, reads: usize) -> bool {
    saved.saturating_mul(4 - reads.min(4)) > suffix.saturating_add(512)
}

// The marker replaces only a contiguous, identical filename. Keep every
// separator, line number and byte of the matched source, including CRLF.
pub(crate) fn compact_paths(text: &str) -> Option<String> {
    static RECORD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([A-Za-z0-9_@./-]{8,256}\.[A-Za-z0-9_]{1,12})(?::[0-9]{1,10}:|-[0-9]{1,10}-)")
            .unwrap()
    });
    if !(512..=32768).contains(&text.len()) || !text.contains('/') || text.contains('\0') {
        return None;
    }
    let mut saved = 0;
    let mut prior = "";
    let mut result = String::new();
    let mut start = 0;
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        if line.starts_with("=:") || line.starts_with("=-") {
            return None;
        }
        let path = RECORD
            .captures(line)
            .and_then(|c| c.get(1))
            .map_or("", |m| m.as_str());
        if path == prior && path.contains('/') {
            if start == 0 {
                result.push_str("[= repeats the preceding file path]\n");
            }
            result.push_str(&text[start..pos]);
            result.push('=');
            saved += path.len() - 1;
            start = pos + path.len();
        }
        pos += line.len();
        prior = path;
    }
    if saved < 256 {
        return None;
    }
    result.push_str(&text[start..]);
    Some(result)
}

// A spec footer can disagree with the status of a compound command.
// Keep the receipt verbatim and never retry or infer an exit code.
pub(crate) fn development_view(text: &str, workflow: bool) -> Option<String> {
    static FAILED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?:^|\n)ℹ tests [0-9]+\r?\nℹ suites [0-9]+\r?\nℹ pass [0-9]+\r?\nℹ fail [1-9][0-9]*\r?(?:\n|$)"
    ).unwrap()
    });
    const NOTE: &str =
        "[Test report includes failures. Check diagnostics before treating the run as passed.]\n";
    if workflow
        && text.len() + NOTE.len() <= 32768
        && text.contains("ℹ fail ")
        && FAILED.is_match(text)
    {
        return Some(format!("{NOTE}{text}"));
    }
    compact_paths(text)
}

// The caller supplies the start of the second subsequent closed unit. Price
// a candidate exactly once against that prefix, independent of later appends.
pub(super) fn edits(
    rows: &[Value],
    from: usize,
    boundaries: &[(usize, usize)],
    arm: Arm,
) -> HashMap<usize, String> {
    let mut edits = HashMap::new();
    if arm == Arm::C {
        let workflow = std::env::var("NOVA_ACP_WORKFLOW").as_deref() == Ok("1");
        for (i, m) in rows.iter().enumerate().skip(from) {
            let d = &m["details"];
            if m["role"] != "toolResult"
                || m["isError"] != false
                || !matches!(m["toolName"].as_str(), Some("bash" | "bash_poll"))
                || !d["acpLogPreview"].is_null()
                || d["running"] == true
                || d["killed"] == true
                || !d["terminalContractUnavailable"].is_null()
                || d["truncated"] == true
            {
                continue;
            }
            if let Some([part]) = m["content"].as_array().map(Vec::as_slice) {
                if part["type"] == "text" {
                    if let Some(text) = part["text"]
                        .as_str()
                        .and_then(|s| development_view(s, workflow))
                    {
                        edits.insert(i, text);
                    }
                }
            }
        }
    }
    if arm == Arm::A
        || !rows
            .iter()
            .skip(from)
            .any(|m| m["details"]["acpLogPreview"].is_string())
    {
        return edits;
    }
    let mut paths = HashSet::new();
    let mut read_ids = HashSet::new();
    let mut bytes = vec![0usize];
    let mut reads = vec![0usize];
    for (i, m) in rows.iter().enumerate() {
        let d = &m["details"];
        let name = m["toolName"].as_str().unwrap_or("");
        let log = i >= from
            && m["role"] == "toolResult"
            && matches!(name, "bash" | "bash_poll")
            && d["exitCode"].is_i64()
            && d["running"] != true
            && d["killed"] != true
            && m["content"]
                .as_array()
                .is_some_and(|a| a.len() == 1 && a[0]["type"] == "text");
        if log {
            if let (Some(path), Some(sample)) = (
                d["archivedToolOutput"].as_str(),
                d["acpLogPreview"].as_str(),
            ) {
                if !path.is_empty() && sample.len() <= 8192 {
                    paths.insert(path);
                    edits.insert(i, sample.to_owned());
                }
            }
        }
        if m["role"] == "assistant" {
            for part in m["content"].as_array().into_iter().flatten() {
                if part["type"] == "toolCall"
                    && part["name"] == "read"
                    && part["arguments"]["path"]
                        .as_str()
                        .is_some_and(|p| paths.contains(p))
                {
                    if let Some(id) = part["id"].as_str() {
                        read_ids.insert(id);
                    }
                }
            }
        }
        let read = i >= from
            && m["role"] == "toolResult"
            && m["isError"] == false
            && (matches!(name, "recall" | "search_context")
                || (name == "read"
                    && m["toolCallId"]
                        .as_str()
                        .is_some_and(|id| read_ids.contains(id))));
        reads.push(reads[i] + usize::from(read));
        let len = || match &m["content"] {
            Value::String(s) => s.len(),
            Value::Array(a) => a
                .iter()
                .map(|p| {
                    p["text"]
                        .as_str()
                        .map_or_else(|| p.to_string().len(), str::len)
                })
                .sum(),
            _ => 0,
        };
        bytes.push(bytes[i].saturating_add(edits.get(&i).map_or_else(len, String::len)));
    }
    for &(i, end) in boundaries {
        let Some(sample) = edits.get(&i) else {
            continue;
        };
        let m = &rows[i];
        let d = &m["details"];
        if m["isError"] != false
            || d["exitCode"] != 0
            || !d["terminalContractUnavailable"].is_null()
        {
            continue;
        }
        let Some(path) = d["archivedToolOutput"].as_str() else {
            continue;
        };
        if !d["acpLogPreview"].is_string()
            || sample.starts_with("[Partial log, consecutive counters]")
            || sample.starts_with("[Partial test report,")
        {
            continue;
        }
        let compact = format!(
            "{}\n[… older log, exit=0, read {path} …]\n{}",
            sample.split("\n[Head]\n").next().unwrap_or_default(),
            tail(sample, 640)
        );
        let gain = sample.len().saturating_sub(compact.len());
        if gain >= 1024
            && (arm == Arm::B || profitable(gain, bytes[end] - bytes[i + 1], reads[end]))
        {
            edits.insert(i, compact);
        }
    }
    edits
}

pub(super) fn apply(m: &mut Value, edit: Option<&String>) {
    if let Some(details) = m.get_mut("details").and_then(Value::as_object_mut) {
        details.remove("acpLogPreview");
    }
    if let Some(s) = edit {
        m["content"][0]["text"] = json!(s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(suffix: usize, reread: bool) -> Vec<Value> {
        let raw = "HTTP 503 retry\n".repeat(2000)
            + "错误 TS2322 service.ts:96\n"
            + &"HTTP 503 retry\n".repeat(2000);
        let path = "archive/test.txt";
        let sample = preview(&raw, path, 0, Arm::B).unwrap();
        let target = if reread { path } else { "other" };
        vec![
            json!({"role":"assistant","content":[{"type":"toolCall","id":"a","name":"bash","arguments":{}}]}),
            json!({"role":"toolResult","toolName":"bash","toolCallId":"a","content":[{"type":"text","text":"baseline"}],"isError":false,
                "details":{"exitCode":0,"archivedToolOutput":path,"acpLogPreview":sample}}),
            json!({"role":"assistant","content":[{"type":"toolCall","id":"b","name":"read","arguments":{"path":target}}]}),
            json!({"role":"toolResult","toolName":"read","toolCallId":"b","isError":false,"content":[{"type":"text","text":"x".repeat(suffix)}]}),
            json!({"role":"user","content":"continue"}),
        ]
    }
    #[test]
    fn keep_ordered_revision_endpoints() {
        let pad = "progress event\n".repeat(3000);
        let raw = format!("{pad}build=0123abcd\nbuild=aa776655\nbuild=89abcdef\n{pad}");
        let text = preview(&raw, "log.txt", 0, Arm::B).unwrap();
        assert!(text.find("0123abcd").unwrap() < text.find("89abcdef").unwrap());
    }
    #[test]
    fn many_retries_preserve_rare_failures_and_sample_boundaries() {
        let mut rows: Vec<_> = (0..200)
            .map(|i| format!("error: reconnect id={i:08x}"))
            .collect();
        rows.insert(112, "fatal: disk full on volume Z".into());
        let padding = "progress event\n".repeat(3000);
        let raw = format!("{padding}{}\n{padding}", rows.join("\n"));
        let text = preview(&raw, "archive/test.txt", 3, Arm::C).unwrap();
        for token in [
            "200 occurrences",
            "id=00000000",
            "id=000000c7",
            "fatal: disk full",
            "archive/test.txt",
            "exit=3",
        ] {
            assert!(text.contains(token), "{token}");
        }
        assert!(text.len() <= 8192);
        assert!(preview(&raw, "archive/test.txt", 0, Arm::B).is_none());
        assert!(preview(&raw, "archive/test.txt", 3, Arm::A).is_none());
    }
    #[test]
    fn distinct_error_ids_are_not_counters() {
        let raw = "working\n".repeat(6000)
            + "error: ref aabbcc22\nerror: ref aabbcc33\n"
            + &"working\n".repeat(6000);
        let result = preview(&raw, "archive", 1, Arm::B).unwrap();
        assert!(result.contains("aabbcc22") && result.contains("aabbcc33"));
    }

    #[test]
    fn many_errors_and_long_lines() {
        let mut text = "progress\n".repeat(4000);
        for letter in 'a'..='p' {
            text += &format!("error: module {letter}\n");
        }
        text += &format!("bundle {} final-reference\n", "x".repeat(900));
        text += &"progress\n".repeat(4000);
        let sample = preview(&text, "archive", 1, Arm::C).unwrap();
        assert!(sample.contains("module p") && sample.contains("final-reference"));
        assert!(sample.len() <= 8192);
        let middle = format!(
            "{}{} unique-id {}",
            "progress\n".repeat(6000),
            "x".repeat(640),
            "y".repeat(640)
        );
        assert!(preview(&middle, "archive", 0, Arm::C)
            .unwrap()
            .contains("unique-id"));
        assert!(preview(&(middle + &"a".repeat(4000)), "archive", 0, Arm::C).is_none());
    }

    #[test]
    fn archive_and_exact_diagnostics() {
        let rows = fixture(0, false);
        let b = edits(&rows, 0, &[(1, 4)], Arm::B);
        assert!(b[&1].contains("错误 TS2322 service.ts:96"));
        assert!(b[&1].contains("older log"));
        assert!(b[&1].contains("archive/test.txt"));
        assert!(edits(&rows, 0, &[(1, 4)], Arm::A).is_empty());
        assert!(preview(&"a".repeat(40000), "", 0, Arm::C).is_none());
        let mut projected = rows[1].clone();
        apply(&mut projected, b.get(&1));
        assert!(projected["details"]["acpLogPreview"].is_null());
        assert_eq!(rows[1]["content"][0]["text"], "baseline");
    }
    #[test]
    fn cold_prefix_and_reread_risk() {
        let run = |size, read| {
            edits(&fixture(size, read), 0, &[(1, 4)], Arm::C)[&1].contains("older log")
        };
        assert!(run(8500, false));
        assert!(!run(8500, true));
        assert!(!run(20000, false));
    }
    #[test]
    fn failed_or_protected_results_remain_at_ingress_quality() {
        let mut rows = fixture(0, false);
        assert!(!edits(&rows, 0, &[], Arm::B)[&1].contains("older log"));
        rows[1]["isError"] = json!(true);
        assert!(!edits(&rows, 0, &[(1, 4)], Arm::B)[&1].contains("older log"));
        rows[1]["details"]["archivedToolOutput"] = Value::Null;
        assert!(edits(&rows, 0, &[(1, 4)], Arm::B).is_empty());
    }
}

#[cfg(test)]
mod counter_tests {
    use super::*;
    #[test]
    fn compact_only_verified_successful_runs_at_ingress() {
        let mut lines: Vec<_> = (0..1400)
            .map(|i| format!("PASS merge status for record {i}"))
            .collect();
        lines[511] = "warning: skipped segment 511".into();
        lines[750] = "PASS merge status for record 000750".into();
        lines[801] = "ERROR unexpected delay 801".into();
        let raw = lines.join("\n");
        let result = preview(&raw, "log.txt", 0, Arm::C).unwrap();
        assert!(result.len() < 1200);
        for i in [0, 510, 511, 512, 749, 750, 751, 801, 1399] {
            assert!(result.lines().any(|s| s == lines[i]));
        }
        assert!(!preview(&raw, "log.txt", 1, Arm::C)
            .unwrap()
            .contains("consecutive counters"));
        assert!(!preview(&raw, "log.txt", 0, Arm::B)
            .unwrap()
            .contains("consecutive counters"));
    }
}

#[cfg(test)]
mod report_tests {
    use super::*;
    #[test]
    fn require_full_and_consistent_report_and_keep_failure_evidence() {
        let mut lines: Vec<_> = (0..8).map(|n| format!("✔ case {n} (1.2ms)")).collect();
        lines.extend(
            [
                "warning: retry",
                "✖ failed assertion",
                "ℹ tests 9",
                "ℹ suites 0",
                "ℹ pass 8",
                "ℹ fail 1",
                "ℹ cancelled 0",
                "ℹ skipped 0",
                "ℹ todo 0",
                "ℹ duration_ms 50",
                "expected 42, got 43",
            ]
            .map(String::from),
        );
        let report = lines.join("\r\n");
        let body = sample_passing_rows(&report, 1).unwrap();
        assert!(body.contains("case 0") && body.contains("case 7") && !body.contains("case 3"));
        assert!(body.ends_with(&lines[8..].join("\r\n")));
        assert!(sample_passing_rows(&report, 0).is_none());
        for (from, to) in [
            ("pass 8", "pass 7"),
            ("duration_ms 50", "duration_ms ..."),
            ("✖ failed", "other"),
            ("expected 42", "ℹ tests 1"),
            ("skipped 0", "skipped 1"),
            ("✔ case 4", "other"),
        ] {
            assert!(sample_passing_rows(&report.replace(from, to), 1).is_none());
        }
        assert!(test_report(&report, 1, Arm::C).is_none());
        assert!(report_preview(&body, "", 1).is_none());
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;
    #[test]
    fn preserve_grep_boundaries_and_bytes() {
        let p = "src/alpha-beta/components/File.tsx";
        let q = "src/alpha-beta/components/Other.tsx";
        let raw = format!(
            "{p}:10:中文\r\n{p}-11-   \r\n--\r\n{}warning\r\n{q}:123:keep\r\n{p}:124:end",
            (100..116)
                .map(|i| format!("{q}:{i}:v={i}\r\n"))
                .collect::<String>()
        );
        let view = compact_paths(&raw).unwrap();
        assert!(view.contains(&format!(
            "{p}:10:中文\r\n=-11-   \r\n--\r\n{q}:100:v=100\r\n=:101:v=101"
        )));
        assert!(view.ends_with(&format!("warning\r\n{q}:123:keep\r\n{p}:124:end")));
        assert_eq!(
            view.split_once('\n')
                .unwrap()
                .1
                .replace("\n=-", &format!("\n{p}-"))
                .replace("\n=:", &format!("\n{q}:")),
            raw
        );
        for bad in [
            format!("{raw}\n=:55:literal"),
            format!("\0{raw}"),
            format!("{p}:1:tiny"),
        ] {
            assert!(compact_paths(&bad).is_none());
        }
        let mut rows = vec![
            json!({"role":"toolResult","toolName":"bash","isError":false,
            "details":{"exitCode":0},"content":[{"type":"text","text":raw}]}),
        ];
        for arm in [Arm::A, Arm::B] {
            assert!(edits(&rows, 0, &[], arm).is_empty());
        }
        assert_eq!(edits(&rows, 0, &[], Arm::C).get(&0), Some(&view));
        assert!(edits(&rows, 1, &[], Arm::C).is_empty());
        rows[0]["details"]["running"] = json!(true);
        assert!(edits(&rows, 0, &[], Arm::C).is_empty());
        rows[0]["details"]["running"] = json!(false);
        rows[0]["isError"] = json!(true);
        assert!(edits(&rows, 0, &[], Arm::C).is_empty());
    }
}

#[cfg(test)]
mod workflow_tests {
    use super::*;

    #[test]
    fn opt_in_only_for_the_candidate() {
        for a in [Arm::A, Arm::B] {
            assert_eq!(development_guide(a, Some("1")), "");
        }
        for flag in [None, Some("0"), Some("false")] {
            assert_eq!(development_guide(Arm::C, flag), "");
        }
        let guide = development_guide(Arm::C, Some("1"));
        assert!(guide.starts_with('\n') && guide.len() <= 1100);
        assert!(guide.contains("verification") && guide.contains("required"));
    }

    #[test]
    fn compound_failure_advisory_preserves_the_report() {
        let raw = "ℹ tests 2\r\nℹ suites 0\r\nℹ pass 1\r\nℹ fail 1\r\nactual: 2\r\nexpected: 1\r\ndiff --git a/file b/file";
        let annotated = development_view(raw, true).unwrap();
        assert!(annotated.starts_with("[Test report") && annotated.ends_with(raw));
        assert!(development_view(raw, false).is_none());
        assert!(development_view("ℹ fail 1", true).is_none());
        assert!(development_view(&raw.replace("fail 1", "fail 0"), true).is_none());
        assert!(development_view(&format!("{raw}{}", "x".repeat(32768)), true).is_none());
    }
}
