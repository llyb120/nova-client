//! Request-local candidates. An ID always resolves to a selection built from the same workspace.
use super::*;

impl Workspace {
    /// Only a single, unambiguous definition lookup can bypass the selector. In particular,
    /// don't treat a partial grep, a request about callers, or prose mentioning a name as one.
    pub(super) fn exact_definition(&self, task: &str) -> Option<Selection> {
        static LOOKUP: OnceLock<Regex> = OnceLock::new();
        let lookup = LOOKUP.get_or_init(|| Regex::new(
            r"^(?:(?:查找|查看|定位|找到|找出|找一下|搜索)\s*(?:函数|符号|方法)?\s*|(?i:find|locate|show)\s+(?:(?i:definition of|function)\s+)?)?[`]?([a-zA-Z_][a-zA-Z0-9_]{2,79})[`]?(?:\(\))?\s*(?:的)?(?:定义|实现|源码|在哪里|在哪)?[。?？]?$"
        ).unwrap());
        let name = lookup.captures(task.trim())?.get(1)?.as_str();
        if (!name.contains('_') && !name.chars().skip(1).any(|ch| ch.is_ascii_uppercase()))
            || !self.notes.is_empty()
            || self.files.len() >= MAX_PROJECT_FILES
        {
            return None;
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        let eligible =
            |f: &str| is_code_file(f) && !anchor_noise_path(f) && !is_test_or_fixture_path(f);
        let mut files = Vec::new();
        if self.files.len() <= IN_PROCESS_GREP_FILE_LIMIT {
            // Scan bytes in parallel. Materializing every line in the project just to find
            // the handful of files containing one identifier can exhaust the lookup deadline.
            let matcher = aho_corasick::AhoCorasick::new([name]).ok()?;
            let workers = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8));
            let chunk_size = self.files.len().div_ceil(workers).max(16);
            files = std::thread::scope(|scope| {
                let scans = self
                    .files
                    .chunks(chunk_size)
                    .map(|chunk| {
                        scope.spawn(|| {
                            let mut matches = Vec::new();
                            for file in chunk.iter().filter(|f| eligible(f)) {
                                if Instant::now() >= deadline {
                                    return None;
                                }
                                let bytes = read_bytes_confined(&self.root, file).ok()?;
                                if matcher.is_match(&bytes) {
                                    matches.push(file.clone());
                                }
                            }
                            Some(matches)
                        })
                    })
                    .collect::<Vec<_>>();
                let mut result = Vec::new();
                for scan in scans {
                    result.extend(scan.join().ok()??);
                }
                Some(result)
            })?;
        } else {
            // No per-file line caps here. Nested roots require separate discovery, so defer to
            // regular exploration instead of inferring uniqueness from the outer worktree.
            if self.nested.is_some() {
                return None;
            }
            let args = [
                "--files-with-matches",
                "--null",
                "--hidden",
                "--fixed-strings",
                "--max-filesize",
                "2M",
                "--glob",
                "!.git",
                "-e",
                name,
                ".",
            ]
            .map(String::from);
            let bytes = run_command_until_limited(&self.root, "rg", &args, Some(deadline), 65536)?;
            if bytes.len() >= 65536 {
                return None;
            }
            for path in std::str::from_utf8(&bytes).ok()?.split_terminator('\0') {
                let file = normalize_rel(path);
                if self.allowed.contains(&file) && eligible(&file) {
                    files.push(file);
                }
            }
        }
        if files.len() > 24 {
            return None;
        }
        let mut found = None;
        for file in files {
            if Instant::now() >= deadline {
                return None;
            }
            let lines = self.cached_lines(&file).ok()?;
            let entry = scan_source(&lines.join("\n"), &file);
            for sym in entry
                .syms
                .iter()
                .filter(|s| s.name == name && s.kind != "impl")
            {
                if found.is_some()
                    || sym.ln == 0
                    || sym.end < sym.ln
                    || sym.end > lines.len()
                    || matches!(sym.kind.as_str(), "prop" | "mod")
                    || (sym.kind == "class" && sym.end - sym.ln >= 200)
                    || test_ranges(&file, &entry, &lines).iter().any(|&(a, b)| a <= sym.ln && sym.ln <= b)
                {
                    return None;
                }
                found = Some(Selection {
                    file: file.clone(),
                    symbols: vec![name.into()],
                    ..Default::default()
                });
            }
        }
        found
    }

    pub(super) fn rank_candidates(
        &self,
        task: &str,
        explicit: &[String],
        hits: &[SearchRow],
        paths: &[String],
        want_tests: bool,
        out: &mut String,
    ) -> Vec<Selection> {
        // Reserve space for module paths even when an unrelated file repeats a search term.
        let mut files = Vec::new();
        for file in explicit.iter()
            .chain(hits.iter().take(6).map(|h| &h.file))
            .chain(paths)
            .chain(hits.iter().map(|h| &h.file))
        {
            if !files.contains(file) && (want_tests || !is_test_or_fixture_path(file)) {
                files.push(file.clone());
            }
        }
        let graph = self.catalog(&files, task, hits, want_tests);
        let mut selections = Vec::new();
        let mut per_file = HashMap::new();
        let offset = out.len();
        for &i in &graph.order {
            let node = &graph.nodes[i];
            let file = &node.file;
            let count = per_file.entry(file).or_insert(0usize);
            if *count >= 6 { continue; }
            let Ok(lines) = self.cached_lines(file) else { continue };
            let sym = &node.sym;
            let mut clue = clip_line(lines[sym.ln - 1].trim(), 100);
            if let Some(n) = node.anchor.filter(|&n| n != sym.ln) {
                clue.push_str(&format!(" | {n}: {}", clip_line(lines[n - 1].trim(), 88)));
            }
            if !node.targets.is_empty() {
                let mut targets = node.targets.clone();
                targets.sort_by_key(|&j| std::cmp::Reverse(graph.nodes[j].score));
                let list = targets.iter().take(4).map(|&j| graph.nodes[j].sym.name.as_str())
                    .collect::<Vec<_>>().join(", ");
                clue.push_str(&format!(" → {}", clip_line(&list, 100)));
            }
            let row = format!("[#{}] {file}:{}-{} {clue}\n", selections.len() + 1, sym.ln, sym.end);
            if out.len() + row.len() - offset > 4800 || selections.len() == 36 { break; }
            if selections.is_empty() {
                out.push_str("\n## 可直接选择的候选定义（→ 为静态调用线索）\n");
            }
            selections.push(node.selection());
            out.push_str(&row);
            *count += 1;
        }
        selections
    }
}

fn identifiers(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
}

/// Preserve explicitly named definitions and a few actual call sites for caller queries.
/// These are evidence windows, not a claim that dynamic dispatch has been resolved.
pub(super) fn related_selections(
    task: &str,
    candidates: &[Selection],
    hits: &[SearchRow],
) -> Vec<Selection> {
    let names = identifiers(task)
        .filter(|w| w.contains('_') || w.chars().skip(1).any(|c| c.is_ascii_uppercase()))
        .collect::<HashSet<_>>();
    let mut selected = Vec::new();
    for sel in candidates {
        let Some(name) = sel.symbols.first().filter(|n| names.contains(n.as_str())) else {
            continue;
        };
        if candidates
            .iter()
            .filter(|s| s.symbols.first() == Some(name))
            .count()
            != 1
        {
            continue;
        }
        selected.push(sel.clone());
        if ["调用方", "调用链", "谁调用", "caller", "call site"]
            .iter()
            .any(|w| task.contains(w))
        {
            let mut seen = HashSet::new();
            for hit in hits
                .iter()
                .filter(|r| {
                    let Some((before, after)) = r.text.split_once(name) else {
                        return false;
                    };
                    after.trim_start().starts_with('(')
                        && !before.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                        && !["fn", "func", "def", "function"]
                            .contains(&before.split_whitespace().next_back().unwrap_or(""))
                        && !before.trim_start().starts_with("//")
                        && seen.insert(&r.file)
                })
                .take(2)
            {
                selected.push(Selection {
                    file: hit.file.clone(),
                    start: Some(hit.ln.saturating_sub(4).max(1)),
                    end: Some(hit.ln + 6),
                    ..Default::default()
                });
            }
        }
        if selected.len() >= 6 {
            break;
        }
    }
    selected
}

pub(super) fn test_ranges(file: &str, entry: &FileEntry, lines: &[String]) -> Vec<(usize, usize)> {
    if !file.ends_with(".rs") { return Vec::new(); }
    let mut ranges = Vec::new();
    for sym in &entry.syms {
        if sym.ln == 0 || sym.ln > lines.len() || sym.end < sym.ln { continue; }
        if ranges.last().is_some_and(|&(_, end)| sym.ln <= end) { continue; }
        let attr = lines[sym.ln.saturating_sub(4)..sym.ln].iter().any(|l| {
            let line = l.trim_start();
            line.starts_with("#[") && (line.contains("#[test]") || line.contains("::test]") || line.contains("#[cfg(test)]"))
        });
        if attr || (sym.kind == "mod" && sym.name.contains("test")) {
            ranges.push((sym.ln, sym.end));
        }
    }
    ranges
}
