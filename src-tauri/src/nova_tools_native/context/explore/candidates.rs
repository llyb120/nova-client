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
                    || is_test_symbol(&file, &entry, &lines, sym)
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
        let mut files = Vec::new();
        for file in explicit
            .iter()
            .chain(hits.iter().map(|h| &h.file))
            .chain(paths)
        {
            if files.len() == 12 {
                break;
            }
            if !files.contains(&file) && (want_tests || !is_test_or_fixture_path(file)) {
                files.push(file);
            }
        }
        let terms = split_code_words(task)
            .into_iter()
            .filter(|w| !stop_word(w))
            .take(16)
            .collect::<HashSet<_>>();
        let names = identifiers(task).collect::<HashSet<_>>();
        let mut ranked = Vec::new();
        let mut scanned = 0;
        for file in files {
            let Ok(lines) = self.cached_lines(file) else {
                continue;
            };
            scanned += lines.iter().map(String::len).sum::<usize>();
            if scanned > 1024 * 1024 {
                break;
            }
            let entry = scan_source(&lines.join("\n"), file);
            let mut local = Vec::new();
            let anchors = hits
                .iter()
                .filter(|hit| &hit.file == file)
                .map(|h| h.ln)
                .collect::<Vec<_>>();
            for sym in &entry.syms {
                if sym.ln == 0
                    || sym.end < sym.ln
                    || sym.end > lines.len()
                    || matches!(sym.kind.as_str(), "impl" | "mod" | "prop")
                {
                    continue;
                }
                let anchor = anchors
                    .iter()
                    .copied()
                    .find(|n| (sym.ln..=sym.end).contains(n));
                let exact = sym.name.len() >= 3 && names.contains(sym.name.as_str());
                let overlap = split_code_words(&sym.name)
                    .iter()
                    .filter(|w| terms.contains(*w))
                    .count();
                let score = 100 * usize::from(exact)
                    + 25 * usize::from(anchor.is_some())
                    + 8 * overlap
                    + 2 * usize::from(sym.exp)
                    + usize::from(sym.depth == 0);
                local.push((score, sym, anchor));
            }
            local.sort_by_key(|(score, sym, _)| (std::cmp::Reverse(*score), sym.ln));
            for (score, sym, anchor) in local
                .into_iter()
                .filter(|(_, sym, _)| want_tests || !is_test_symbol(file, &entry, &lines, sym))
                .take(6)
            {
                let mut selection = Selection {
                    file: file.clone(),
                    ..Default::default()
                };
                if entry.syms.iter().filter(|s| s.name == sym.name).count() == 1 {
                    selection.symbols.push(sym.name.clone());
                } else {
                    selection.start = Some(sym.ln);
                    selection.end = Some(sym.end);
                }
                let mut clue = clip_line(lines[sym.ln - 1].trim(), 100);
                if let Some(n) = anchor.filter(|&n| n != sym.ln) {
                    clue.push_str(&format!(" | {n}: {}", clip_line(lines[n - 1].trim(), 88)));
                }
                ranked.push((
                    score,
                    selection,
                    format!("{file}:{}-{} {clue}", sym.ln, sym.end),
                ));
            }
        }
        ranked.sort_by_key(|r| std::cmp::Reverse(r.0));
        let mut selections = Vec::new();
        let offset = out.len();
        for (_, sel, clue) in ranked.into_iter().take(36) {
            if selections.is_empty() {
                out.push_str("\n## 可直接选择的候选定义\n");
            }
            if out.len() + clue.len() - offset > 4800 {
                break;
            }
            selections.push(sel);
            out.push_str(&format!("[#{}] {clue}\n", selections.len()));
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

fn is_test_symbol(file: &str, entry: &FileEntry, lines: &[String], sym: &Symbol) -> bool {
    if !file.ends_with(".rs") {
        return false;
    }
    let has_attr = |s: &Symbol| {
        lines[s.ln.saturating_sub(4)..s.ln.min(lines.len())]
            .iter()
            .any(|l| l.contains("#[test]") || l.contains("::test]") || l.contains("#[cfg(test)]"))
    };
    has_attr(sym)
        || entry.syms.iter().any(|s| {
            s.kind == "mod"
                && s.ln <= sym.ln
                && s.end >= sym.end
                && (s.name.contains("test") || has_attr(s))
        })
}
