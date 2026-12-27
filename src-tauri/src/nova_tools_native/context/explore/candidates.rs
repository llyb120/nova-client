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
        let eligible = |f: &str| is_code_file(f) && !anchor_noise_path(f) && !is_test_or_fixture_path(f);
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
            let source = self.source(&file, &lines);
            for (idx, sym) in source
                .entry
                .syms
                .iter()
                .enumerate()
                .filter(|(_, s)| s.name == name && s.kind != "impl")
            {
                if found.is_some()
                    || sym.ln == 0
                    || sym.end < sym.ln
                    || sym.end > lines.len()
                    || matches!(sym.kind.as_str(), "prop" | "mod")
                    || (sym.kind == "class" && sym.end - sym.ln >= 200)
                    || source.tests[idx]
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
        hits: &[Anchor],
        paths: &[String],
        want_tests: bool,
        out: &mut String,
    ) -> Vec<Selection> {
        let mut files = Vec::new();
        // Reserve opportunities for both paths and actual hits, then borrow unused slots.
        let mut seen = HashSet::new();
        let mut include = |file: &String| {
            if is_code_file(file)
                && (want_tests || !is_test_or_fixture_path(file))
                && seen.insert(file.clone())
            {
                files.push(file.clone());
            }
        };
        for file in explicit {
            include(file);
        }
        for n in 0..hits.len().max(paths.len()) {
            if let Some(hit) = hits.get(n) {
                include(&hit.file);
            }
            if let Some(file) = paths.get(n) {
                include(file);
            }
        }
        let catalog = self.catalog(&files, task, hits, want_tests);
        let protected = self.protect_named_overflow(task, explicit, &catalog);
        let mut selections = Vec::new();
        let mut per_file = HashMap::new();
        let mut rows = Vec::new();
        let heading = "\n## 可直接选择的候选定义（→ 为静态调用线索）\n";
        let mut remaining = 4800 - heading.len();
        // Only a verified, fully resolved set of explicitly named definitions can
        // borrow slots from the normal per-file diversity cap. Preserve legacy
        // ordering and budgets for all other requests.
        let order = catalog.order.iter().copied().filter(|i| protected.contains(i))
            .chain(catalog.order.iter().copied().filter(|i| !protected.contains(i)));
        for i in order {
            let node = &catalog.nodes[i];
            let file = &node.file;
            let count = per_file.entry(file).or_insert(0);
            if *count >= 6 && !protected.contains(&i) {
                continue;
            }
            let Ok(lines) = self.cached_lines(file) else {
                continue;
            };
            let row = node.row(&lines, selections.len() + 1);
            if row.len() + 1 > remaining {
                continue;
            }
            remaining -= row.len() + 1;
            rows.push((i, row));
            selections.push(node.selection());
            *count += 1;
            if selections.len() == 36 {
                break;
            }
        }
        // Allocate optional hints only after all definition rows have their space.
        if !rows.is_empty() {
            out.push_str(heading);
        }
        let broad = overview(task);
        for (i, row) in rows {
            out.push_str(&row);
            let mut first = true;
            let mut targets = catalog.nodes[i].targets.clone();
            targets.sort_by_key(|&j| std::cmp::Reverse(catalog.nodes[j].rank(broad)));
            for &j in targets.iter().take(3) {
                let name = &catalog.nodes[j].sym.name;
                let prefix = if first { " → " } else { ", " };
                let bytes = prefix.len() + name.len();
                if bytes > remaining || bytes > 48 {
                    continue;
                }
                remaining -= bytes;
                out.push_str(prefix);
                out.push_str(name);
                first = false;
            }
            out.push('\n');
        }
        selections
    }

    // A named multi-definition request is not a broad file request. Require an
    // exact identifier set in explicitly scoped, already nominated short files.
    // Ambiguous, unknown, overly large, or unscoped requests retain the old ranker.
    fn protect_named_overflow(&self, task: &str, explicit: &[String], catalog: &Catalog) -> HashSet<usize> {
        const MAX_NAMED: usize = 12;
        const MAX_NAMED_SOURCE_BYTES: usize = 8 * 1024;
        if explicit.is_empty() { return HashSet::new(); }
        let Some(names) = explicit_code_names(task, MAX_NAMED) else { return HashSet::new(); };
        if names.len() <= 6 { return HashSet::new(); }

        let mut protected = HashSet::new();
        let mut per_file = HashMap::new();
        let mut source_bytes = 0usize;
        let mut row_bytes = 0usize;
        for name in names {
            let mut matches = catalog.nodes.iter().enumerate().filter(|(_, n)| n.sym.name == name);
            let Some((i, node)) = matches.next() else { return HashSet::new(); };
            if matches.next().is_some() || !node.unique || !node.exact
                || !matches!(node.sym.kind.as_str(), "fn" | "method")
                || !explicit.contains(&node.file)
                || !(self.explicit.contains(&node.file) || task.contains(&node.file))
            {
                return HashSet::new();
            }
            let Ok(lines) = self.cached_lines(&node.file) else { return HashSet::new(); };
            if lines.len() > MAX_FULL_SELECTION_LINES { return HashSet::new(); }
            source_bytes += block_size(&node.file, &lines, node.sym.ln, node.sym.end);
            // Use a two-digit row ID, so the worst-case protected set fits before
            // emitting anything. Count the same row representation as the ranker.
            row_bytes += node.row(&lines, MAX_NAMED).len() + 1;
            if source_bytes > MAX_NAMED_SOURCE_BYTES
                || row_bytes > 4800 - "\n## 可直接选择的候选定义（→ 为静态调用线索）\n".len()
            {
                return HashSet::new();
            }
            protected.insert(i);
            *per_file.entry(&node.file).or_insert(0usize) += 1;
        }
        // No reason to reorder or borrow diversity slots when every file already
        // fits the original per-file cap.
        if per_file.values().any(|&count| count > 6) { protected } else { HashSet::new() }
    }
}

// Code-like bare names and exact backtick names, excluding path pieces and
// partial identifiers. This is intentionally conservative: unknown names
// disqualify the whole exception, rather than rewarding keyword speculation.
fn explicit_code_names(task: &str, limit: usize) -> Option<HashSet<&str>> {
    static WORD: OnceLock<Regex> = OnceLock::new();
    let word = WORD.get_or_init(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_]{2,79}").unwrap());
    let adjacent = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/' | b'\\' | b'.' | b':');
    let bytes = task.as_bytes();
    let mut names = HashSet::new();
    for m in word.find_iter(task) {
        let before = m.start().checked_sub(1).map(|i| bytes[i]);
        let after = bytes.get(m.end()).copied();
        if before.is_some_and(adjacent) || after.is_some_and(adjacent) { continue; }
        let name = m.as_str();
        let quoted = before == Some(b'`') && after == Some(b'`');
        if quoted || name.contains('_') || name.chars().skip(1).any(|c| c.is_ascii_uppercase()) {
            names.insert(name);
            if names.len() > limit { return None; }
        }
    }
    Some(names)
}

struct Candidate {
    file: String,
    sym: Symbol,
    unique: bool,
    exact: bool,
    anchor: Option<usize>,
    precise: bool,
    overlap: usize,
    path: bool,
    targets: Vec<usize>,
    weight: usize,
}

impl Candidate {
    fn row(&self, lines: &[String], id: usize) -> String {
        let sym = &self.sym;
        let mut clue = clip_line(lines[sym.ln - 1].trim(), 100);
        if let Some(n) = self.anchor.filter(|&n| n != sym.ln) {
            clue.push_str(&format!(" | {n}: {}", clip_line(lines[n - 1].trim(), 88)));
        }
        format!("[#{id}] {}:{}-{} {clue}", self.file, sym.ln, sym.end)
    }

    fn selection(&self) -> Selection {
        let mut sel = Selection {
            file: self.file.clone(),
            ..Default::default()
        };
        if self.unique {
            sel.symbols.push(self.sym.name.clone());
        } else {
            sel.start = Some(self.sym.ln);
            sel.end = Some(self.sym.end);
        }
        sel
    }

    // Lexicographic evidence tiers: call degree can never buy a higher evidence tier.
    fn rank(&self, overview: bool) -> (bool, bool, usize, usize, usize, bool) {
        let relevance = if overview {
            usize::from(self.path)
        } else {
            self.overlap
        };
        let tie = if overview {
            self.targets.len().min(12)
        } else {
            usize::from(self.path) + usize::from(self.sym.depth == 0)
        };
        (
            self.exact,
            self.precise,
            relevance,
            self.weight.min(18),
            tie,
            self.sym.exp,
        )
    }
}

struct Catalog {
    nodes: Vec<Candidate>,
    order: Vec<usize>,
}

pub(super) fn overview(task: &str) -> bool {
    let task = task.to_ascii_lowercase();
    [
        "架构",
        "主链路",
        "整体",
        "工作原理",
        "怎么实现",
        "如何实现",
        "入口",
        "overview",
        "architecture",
    ]
    .iter()
    .any(|w| task.contains(w))
}

impl Workspace {
    fn catalog(&self, files: &[String], task: &str, hits: &[Anchor], want_tests: bool) -> Catalog {
        let broad = overview(task);
        let trace = broad
            || ["调用", "链路", "上下游", "caller", "call chain", "实现"]
                .iter()
                .any(|s| task.contains(s));
        let (limit, mut bytes) = if broad {
            (32, 3 * 1024 * 1024)
        } else {
            (12, 1024 * 1024)
        };
        let names = identifiers(task).collect::<HashSet<_>>();
        let terms = split_code_words(task)
            .into_iter()
            .filter(|w| !stop_word(w))
            .take(24)
            .collect::<HashSet<_>>();
        let mut inputs = Vec::new();
        for file in files.iter().take(64) {
            if inputs.len() >= limit || bytes == 0 {
                break;
            }
            let Ok(lines) = self.cached_lines(file) else {
                continue;
            };
            let size = lines.iter().map(|l| l.len() + 1).sum::<usize>();
            if size > bytes {
                continue;
            }
            bytes -= size;
            inputs.push((file, lines));
        }
        // Parallelize distinct files, never one thread per symbol. Preserve the
        // original ordering even when a later chunk completes first.
        let scan = |(f, lines): &(&String, Arc<Vec<String>>)| {
            let src = self.source(f, lines);
            if trace {
                src.calls(f);
            }
            src
        };
        let workers = thread::available_parallelism().map_or(2, |n| n.get().min(4));
        let sources = if inputs.len() < 4 || workers == 1 {
            inputs.iter().map(scan).collect::<Vec<_>>()
        } else {
            thread::scope(|scope| {
                let jobs = inputs
                    .chunks(inputs.len().div_ceil(workers))
                    .map(|chunk| scope.spawn(move || chunk.iter().map(scan).collect::<Vec<_>>()))
                    .collect::<Vec<_>>();
                jobs.into_iter().flat_map(|j| j.join().unwrap()).collect()
            })
        };
        let mut nodes = Vec::new();
        let mut defs = calls::Bindings::default();
        let mut sites = Vec::new();
        for ((file, lines), src) in inputs.iter().zip(&sources) {
            let path = split_code_words(file).iter().any(|w| terms.contains(w));
            let anchors = hits.iter().filter(|h| h.file == **file).collect::<Vec<_>>();
            let mut counts = HashMap::new();
            for s in &src.entry.syms {
                *counts.entry(&s.name).or_insert(0) += 1;
            }
            let mut owners: Vec<&Symbol> = Vec::new();
            let mut local = Vec::new();
            for (k, sym) in src.entry.syms.iter().enumerate() {
                if sym.ln == 0 || sym.ln > sym.end || sym.end > lines.len() || (!want_tests && src.tests[k]) {
                    continue;
                }
                while owners.last().is_some_and(|s| s.end < sym.ln) {
                    owners.pop();
                }
                let owner = owners.last().map_or("", |s| s.name.as_str());
                if matches!(sym.kind.as_str(), "impl" | "mod" | "class" | "trait") {
                    owners.push(sym);
                }
                let exact = sym.name.len() >= 3
                    && names.contains(sym.name.as_str())
                    && (!broad || sym.depth == 0 || sym.kind != "const" || sym.name.contains('_'));
                if matches!(sym.kind.as_str(), "impl" | "mod" | "prop")
                    || (sym.kind == "const" && sym.depth != 0 && !exact)
                {
                    continue;
                }
                let hit = anchors
                    .iter()
                    .filter(|h| (sym.ln..=sym.end).contains(&h.ln))
                    .max_by_key(|h| h.precise);
                let overlap = split_code_words(&sym.name)
                    .iter()
                    .filter(|w| terms.contains(*w))
                    .count();
                if trace {
                    defs.add(file, owner, sym, nodes.len());
                    local.push((nodes.len(), owner, k));
                }
                nodes.push(Candidate {
                    file: (*file).clone(),
                    sym: sym.clone(),
                    unique: counts[&sym.name] == 1,
                    exact,
                    anchor: hit.map(|h| h.ln),
                    precise: hit.is_some_and(|h| h.precise),
                    overlap,
                    path,
                    targets: vec![],
                    weight: 0,
                });
            }
            if trace {
                sites.push((file, src, local));
            }
        }
        let mut incoming = vec![0; nodes.len()];
        for (file, src, local) in sites {
            let (imports, packages) = defs.imports(self, file, src);
            let calls = src.calls(file);
            for (i, owner, k) in local {
                let mut external = HashSet::new();
                for name in &calls[k] {
                    let Some(j) = defs.resolve(file, owner, name, &imports, &packages, &self.allowed) else {
                        continue;
                    };
                    if i == j || nodes[i].targets.contains(&j) {
                        continue;
                    }
                    let cross = nodes[j].file != **file;
                    if cross {
                        external.insert(nodes[j].file.clone());
                    }
                    nodes[i].targets.push(j);
                    incoming[j] += if cross { 4 } else { 1 };
                }
                nodes[i].weight = nodes[i].targets.len().min(12) + 2 * external.len().min(4);
            }
        }
        // One snapshot only: no propagation through cycles. A thin wrapper can
        // point to the important implementation and vice versa.
        let mut link = vec![0; nodes.len()];
        for (i, node) in nodes.iter().enumerate() {
            for &j in &node.targets {
                link[i] = link[i].max(nodes[j].weight / 4);
                if node.file != nodes[j].file && node.targets.len() >= 6 {
                    link[j] = link[j].max(6);
                } else if node.file == nodes[j].file && incoming[i] >= 4 && nodes[j].targets.len() >= 2 {
                    link[j] = link[j].max(4);
                }
            }
        }
        for (i, node) in nodes.iter_mut().enumerate() {
            node.weight += incoming[i].min(6) + link[i];
        }
        let mut order = (0..nodes.len()).collect::<Vec<_>>();
        order.sort_by_key(|&i| std::cmp::Reverse(nodes[i].rank(broad)));
        Catalog { nodes, order }
    }
}

fn identifiers(s: &str) -> impl Iterator<Item = &str> {
    // Path components and kebab-case words are useful for path/word overlap,
    // but are not separately named definitions. Keep paired code identifiers.
    s.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '/' | '\\'))
        .filter(|w| !w.is_empty() && !w.contains(['-', '\\']) && w.matches('/').count() <= 1)
        .flat_map(|w| w.split('/'))
        .filter(|w| !w.is_empty())
}

/// Preserve explicitly named definitions and a few actual call sites for caller queries.
/// These are evidence windows, not a claim that dynamic dispatch has been resolved.
pub(super) fn related_selections(task: &str, candidates: &[Selection], hits: &[Anchor]) -> Vec<Selection> {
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

// Return verbatim ranges in priority order. A coarse choice never replaces
// explicit ranges, and raw hit windows also work for unparsed declarations.
impl Workspace {
    pub(super) fn focus_sources(
        &self,
        evidence: &Evidence,
        order: &[String],
        coarse: &HashMap<String, usize>,
    ) -> Vec<(String, usize, usize)> {
        if coarse.is_empty() {
            return Vec::new();
        }
        let mut ranges = Vec::new();
        let mut budget = MAX_ASSEMBLED_BYTES * 2 / 3;
        let mut counts = HashMap::new();
        let task = &evidence.task;
        let broad = overview(task);
        let mut files = order
            .iter()
            .filter(|f| is_code_file(f) && (evidence.want_tests || !is_test_or_fixture_path(f)))
            .cloned()
            .collect::<Vec<_>>();
        files.sort_by_key(|f| !coarse.contains_key(f));
        let graph = self.catalog(&files, task, &evidence.hits, evidence.want_tests);
        for i in graph.order {
            let n = &graph.nodes[i];
            let Some(&prefix) = coarse.get(&n.file) else {
                continue;
            };
            let sym = &n.sym;
            let count = counts.entry(&n.file).or_insert(0);
            let hit = n.anchor.is_some() || n.exact;
            if *count >= 5
                || (sym.end <= prefix && !hit)
                || (!hit
                    && (!matches!(sym.kind.as_str(), "fn" | "method" | "const")
                        || (n.overlap == 0 && n.weight == 0 && !sym.exp)))
            {
                continue;
            }
            if !broad && !hit && n.overlap == 0 && evidence.hits.iter().any(|h| h.file == n.file) {
                continue;
            }
            let Ok(lines) = self.cached_lines(&n.file) else {
                continue;
            };
            let start = expand_leading_comments(&lines, sym.ln);
            let size = block_size(&n.file, &lines, start, sym.end);
            if size > budget || size > 64 * 1024 {
                continue;
            }
            budget -= size;
            ranges.push((n.file.clone(), start, sym.end));
            *count += 1;
        }
        for h in &evidence.hits {
            if !coarse.contains_key(&h.file)
                || ranges
                    .iter()
                    .any(|(f, s, e)| f == &h.file && (*s..=*e).contains(&h.ln))
            {
                continue;
            }
            let Ok(lines) = self.cached_lines(&h.file) else {
                continue;
            };
            if h.ln == 0 || h.ln > lines.len() {
                continue;
            }
            let src = self.source(&h.file, &lines);
            if !evidence.want_tests
                && src
                    .entry
                    .syms
                    .iter()
                    .zip(&src.tests)
                    .any(|(s, test)| *test && (s.ln..=s.end).contains(&h.ln))
            {
                continue;
            }
            ranges.insert(
                0,
                (
                    h.file.clone(),
                    h.ln.saturating_sub(5).max(1),
                    (h.ln + 10).min(lines.len()),
                ),
            );
        }
        ranges
    }
}

#[cfg(test)]
mod protected_name_tests {
    use super::*;

    #[test]
    fn explicit_names_are_token_bound_and_bounded() {
        let names = explicit_code_names("find route_case_1, `route_case_2`, readFile, `save` in src/foo_bar.rs and C:\\work\\find_this.rs", 12).unwrap();
        assert_eq!(names, HashSet::from(["route_case_1", "route_case_2", "readFile", "save"]));
        assert!(explicit_code_names("name_one name_two name_three", 2).is_none());
    }

    #[test]
    fn explicit_overflow_protection_is_only_for_resolved_named_requests() {
        let d = tempfile::tempdir().unwrap();
        let path = "handlers.rs";
        let names = (0..8).map(|i| format!("handler_case_{i}")).collect::<Vec<_>>();
        let src = names.iter().map(|n| format!("pub fn {n}() -> u32 {{ 123 }}\n")).collect::<String>();
        std::fs::write(d.path().join(path), &src).unwrap();
        let named = format!("Exact definitions {} in {path}", names.join(", "));
        let ws = Workspace::open(d.path(), None, &[path.into()]).unwrap();
        let rows = ws.briefing(&named, &[]);
        assert_eq!(rows.candidates.len(), 8);
        assert!(rows.candidates.iter().all(|s|s.file==path && names.contains(&s.symbols[0])));
        assert_eq!(ws.briefing(&format!("{named} missing_handler"), &[]).candidates.len(), 6);
        assert_eq!(ws.briefing("Explain the functions in handlers.rs", &[]).candidates.len(), 6);
        assert!(rows.text.lines().filter(|r|r.starts_with("[#")).count()<=36);
    }
}
