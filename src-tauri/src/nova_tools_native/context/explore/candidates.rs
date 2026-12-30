//! Request-local candidates. An ID always resolves to a selection built from the same workspace.
use super::*;

impl Workspace {
    /// A small set of named sources can be returned in full, without a
    /// selector guessing line ranges. Scope is the current CTF request.
    /// More discovery, even one unresolved file or an import, takes the
    /// regular path. Use the same workspace cache and final assembler.
    pub(crate) fn named_sources(&self, task: &str) -> Option<Briefing> {
        if self.scoped.is_some() || !self.notes.is_empty() || task.len() > 2048 {
            return None;
        }
        let lower = task.to_ascii_lowercase();
        let has = |terms: &[&str]| terms.iter().any(|term| lower.contains(term));
        if !has(&["源码", "函数", "定义", "实现", "source", "definition", "function"])
            || has(&[
                "调用方", "调用者", "调用链", "被调用", "引用", "用法", "全仓", "全局", "所有",
                "其他文件", "其它文件", "跨文件", "依赖链", "入口", "哪里用", "哪些地方", "测试", "回归", "提交", "历史", "追踪",
                "caller", "call site", "call chain", "usage", "reference", "elsewhere",
                "test", "diff", "commit", "history", "git ", "trace", "://", "\\",
            ])
        {
            return None;
        }
        static PATH: OnceLock<Regex> = OnceLock::new();
        let path = PATH.get_or_init(|| Regex::new(r"[A-Za-z0-9_./-]+\.[a-zA-Z][A-Za-z0-9]*").unwrap());
        let mut names = Vec::new();
        for m in path.find_iter(task) {
            let file = m.as_str();
            if !self.allowed.contains(file)
                || !is_code_file(file)
                || anchor_noise_path(file)
                || is_test_or_fixture_path(file)
                || !crate::lyra::read::bounded_workspace_path_allowed(file)
                || task[..m.start()].ends_with(['@', '~', ':'])
                || task[m.end()..].starts_with(['/', ':'])
            {
                return None;
            }
            if !names.contains(&file) {
                names.push(file);
            }
        }
        if names.is_empty() || names.len() > 4 {
            return None;
        }
        let stripped = path.replace_all(task, " ");
        let words: HashSet<_> = stripped
            .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
            .filter(|word| word.len() >= 3)
            .collect();
        let mut definitions = HashSet::new();
        let mut budget = 8 * 1024usize;
        let mut picks = Vec::new();
        for file in names {
            let lines = self.cached_lines(file).ok()?;
            if lines.is_empty() || lines.len() > 120 {
                return None;
            }
            for line in lines.iter() {
                budget = budget.checked_sub(line.len() + 1)?;
            }
            let src = self.source(file, &lines);
            if !src.entry.imports.is_empty() {
                return None;
            }
            let mut found = false;
            for (i, sym) in src.entry.syms.iter().enumerate() {
                if words.contains(sym.name.as_str()) {
                    if src.tests[i] || !definitions.insert(sym.name.clone()) {
                        return None;
                    }
                    found = true;
                }
            }
            if !found {
                return None;
            }
            picks.push(Selection { file: file.to_owned(), full: true, ..Default::default() });
        }
        // If another named symbol might be outside that packet, keep searching.
        if words.iter().any(|w| (w.contains('_') || w.chars().skip(1).any(|c| c.is_ascii_uppercase()))
            && !definitions.contains(*w))
        {
            return None;
        }
        let mut picks = picks.into_iter();
        Some(Briefing { direct: picks.next(), related: picks.collect(), ..Default::default() })
    }

    /// For an unqualified symbol only a single, unambiguous definition can bypass the selector.
    /// Do not treat partial grep results, callers or prose mentioning a name as one.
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
        if self.scoped.is_some() || self.files.len() <= IN_PROCESS_GREP_FILE_LIMIT {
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
                                let bytes = self.source_bytes(file).ok()?;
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


pub(super) type FocusRange = (String, usize, usize);
type FocusTier = (bool, bool, usize, usize);

#[derive(Clone)]
struct FocusBody {
    range: FocusRange,
    bytes: usize,
    tier: FocusTier,
}

pub(super) struct FocusSwap {
    pub(super) victim: FocusRange,
    pub(super) replacement: FocusRange,
    victim_bytes: usize,
    replacement_bytes: usize,
}

impl FocusSwap {
    /// A bulk prefix is a requested preview even when the original focused
    /// body already contains it and the pack consequently skips its header.
    /// Never pay for a representative with any overlapping offered header.
    pub(super) fn preserves_headers(&self, headers: &[FocusRange]) -> bool {
        !headers.iter().any(|(file,start,end)| file == &self.victim.0
            && *start <= self.victim.2 && self.victim.1 <= *end)
    }

    // Run only after the original pack has finished, not as another greedy
    // allocation. An actually admitted generic body pays for exactly one
    // complete named body. Every other original accepted range stays intact.
    pub(super) fn apply(
        self,
        included: &mut BTreeMap<String, Vec<(usize, usize)>>,
        omitted: &mut Vec<FocusRange>,
        used_bytes: &mut usize,
        file_lines: &HashMap<String, Arc<Vec<String>>>,
        victim_admitted_as_focus: bool,
    ) -> bool {
        if !victim_admitted_as_focus || self.victim.0 == self.replacement.0
            || self.replacement_bytes > self.victim_bytes
            || self.replacement_bytes > 64 * 1024
        {
            return false;
        }
        let measured = |r: &FocusRange| {
            let lines = file_lines.get(&r.0)?;
            (0 < r.1 && r.1 <= r.2 && r.2 <= lines.len())
                .then(|| block_size(&r.0, lines, r.1, r.2))
        };
        if measured(&self.victim) != Some(self.victim_bytes)
            || measured(&self.replacement) != Some(self.replacement_bytes)
        {
            return false;
        }
        let Some(new_used) = used_bytes.checked_sub(self.victim_bytes)
            .and_then(|n| n.checked_add(self.replacement_bytes))
            .filter(|n| *n <= *used_bytes && *n <= MAX_ASSEMBLED_BYTES) else {
            return false;
        };
        let overlaps = |a: usize, b: usize, r: &FocusRange| a <= r.2 && r.1 <= b;
        let Some(ranges) = included.get(&self.victim.0) else { return false };
        let Some(index) = ranges.iter().position(|&(a,b)| (a,b) == (self.victim.1,self.victim.2)) else {
            return false;
        };
        if ranges.iter().enumerate().any(|(i,&(a,b))| i != index && overlaps(a,b,&self.victim))
            || included.get(&self.replacement.0).is_some_and(|rs|
                rs.iter().any(|&(a,b)| overlaps(a,b,&self.replacement)))
            || omitted.iter().any(|(f,a,b)| f == &self.replacement.0
                && overlaps(*a,*b,&self.replacement))
        {
            return false;
        }
        // An overlapping accepted or already-omitted replacement is unsafe
        // to rewrite (it could duplicate lines or make the omission ledger
        // misleading), so such cases simply keep the original pack.
        included.get_mut(&self.victim.0).unwrap().remove(index);
        included.entry(self.replacement.0).or_default()
            .push((self.replacement.1,self.replacement.2));
        if !omitted.contains(&self.victim) {
            omitted.push(self.victim);
        }
        *used_bytes = new_used;
        true
    }
}

/// A standalone, case-insensitive task token must identify a unique selected
/// file stem. Ambiguous stems never qualify and no mentioned file pays for a
/// different representative. This is only for broad multi-coarse selections.
fn named_coarse_files(
    task: &str, files: &[String], coarse: &HashMap<String, usize>, broad: bool,
) -> (HashSet<String>, HashSet<String>) {
    if !broad || coarse.len() < 2 {
        return (HashSet::new(),HashSet::new());
    }
    let names = identifiers(task).map(str::to_ascii_lowercase).collect::<HashSet<_>>();
    let task_lower = task.to_ascii_lowercase();
    let mut stems: HashMap<String, Option<String>> = HashMap::new();
    let mut mentioned = HashSet::new();
    for file in files {
        let Some(stem) = Path::new(file).file_stem().and_then(|s| s.to_str()) else { continue };
        let stem = stem.to_ascii_lowercase();
        // For the payer, err on the side of retaining a possibly named
        // file (including hyphenated paths or incidental stem substrings).
        // The replacement still needs the stricter standalone identifier.
        if task_lower.contains(&stem) {
            mentioned.insert(file.clone());
        }
        if names.contains(&stem) {
            stems.entry(stem).and_modify(|f| *f = None).or_insert_with(|| Some(file.clone()));
        }
    }
    let named = stems.into_values().flatten().filter(|f| coarse.contains_key(f)).collect();
    (named, mentioned)
}

fn direct_focus_files(graph: &Catalog, hits: &[Anchor]) -> HashSet<String> {
    // Look at the ENTIRE catalog before deciding eligibility, not just the
    // first generic candidate encountered. Later raw hits are still direct
    // evidence, even if their full body did not fit.
    graph.nodes.iter().filter(|n| n.exact || n.precise || n.anchor.is_some())
        .map(|n| n.file.clone()).chain(hits.iter().map(|h| h.file.clone())).collect()
}

fn choose_focus_swap(
    accepted: &[FocusBody], rejected: &[FocusBody],
    mentioned: &HashSet<String>, direct: &HashSet<String>,
) -> Option<FocusSwap> {
    for target in rejected {
        // A lower-ranked incidental implementation in the same file does
        // not represent the first named body. Equal or stronger original
        // graph tiers still suppress an extra swap; direct evidence remains
        // an absolute safeguard, irrespective of tier.
        if direct.contains(&target.range.0)
            || accepted.iter().any(|a| a.range.0 == target.range.0 && a.tier >= target.tier)
        {
            continue;
        }
        // Pay with one unmentioned, non-direct implementation in the same
        // original generic graph tier. No stronger rank, larger budget, or
        // extra arbitrary source can be used. Prefer the last accepted peer.
        let Some(victim) = accepted.iter().rev().find(|v|
            v.tier == target.tier && v.bytes >= target.bytes
                && v.range.0 != target.range.0 && !mentioned.contains(&v.range.0)
                && !direct.contains(&v.range.0)) else { continue };
        return Some(FocusSwap {
            victim: victim.range.clone(), replacement: target.range.clone(),
            victim_bytes: victim.bytes, replacement_bytes: target.bytes,
        });
    }
    None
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
    ) -> (Vec<FocusRange>, Option<FocusSwap>) {
        if coarse.is_empty() {
            return (Vec::new(), None);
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
        let (mut named, mentioned) = named_coarse_files(task, &files, coarse, broad);
        let direct = if named.is_empty() { HashSet::new() }
            else { direct_focus_files(&graph, &evidence.hits) };
        named.retain(|f| !direct.contains(f));
        let track = !named.is_empty();
        let mut seen_named = HashSet::new();
        let mut accepted = Vec::new();
        let mut rejected = Vec::new();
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
            // Record metadata from the existing actual selection pass only.
            // Do not change its order, acceptance, file reads, or budget.
            let implementation = track && matches!(sym.kind.as_str(), "fn" | "method");
            let first_named = implementation && named.contains(&n.file)
                && seen_named.insert(n.file.clone());
            let body = || {
                let r = n.rank(broad);
                FocusBody { range: (n.file.clone(), start, sym.end), bytes: size,
                    tier: (r.0,r.1,r.2,r.3) }
            };
            if size > budget || size > 64 * 1024 {
                if first_named && size > budget && size <= 64 * 1024 {
                    rejected.push(body());
                }
                continue;
            }
            if implementation {
                accepted.push(body());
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
        let swap = if track { choose_focus_swap(&accepted, &rejected, &mentioned, &direct) }
            else { None };
        (ranges, swap)
    }
}

#[cfg(test)]
mod protected_name_tests {
    use super::*;

    fn test_body(file: &str, bytes: usize) -> FocusBody {
        FocusBody { range: (file.into(), 1, 1), bytes,
            tier: (false,false,1,17) }
    }

    #[test]
    fn polaris_focus_single_swap_preserves_late_direct_evidence_and_rank() {
        let files = ["demo/router.rs", "demo/gateway.rs", "demo/evidence.rs"]
            .map(str::to_owned).to_vec();
        let coarse = files.iter().map(|f| (f.clone(), 250)).collect::<HashMap<_, _>>();
        assert!(named_coarse_files("gateway", &files, &coarse, false).0.is_empty());
        assert!(named_coarse_files("architecture gateway", &files,
            &HashMap::from([(files[1].clone(), 250)]), true).0.is_empty());
        assert!(named_coarse_files("architecture gatewayExtra", &files, &coarse, true).0.is_empty());
        let mut ambiguous = files.clone();
        ambiguous.push("other/gateway.rs".into());
        assert!(named_coarse_files("architecture gateway", &ambiguous, &coarse, true).0.is_empty());
        let (named, mentioned) = named_coarse_files("architecture gateway", &files, &coarse, true);
        assert_eq!(named, HashSet::from([files[1].clone()]));
        assert!(named_coarse_files("architecture gateway routerExtra", &files, &coarse, true)
            .1.contains(&files[0]), "uncertain source mentions cannot pay for a swap");

        // In the original counterexample A10 is admitted, B11 rejected, and
        // the later direct body uses 10. The new representative cannot buy
        // admission by displacing that direct body or using more bytes.
        let direct = HashSet::from([files[2].clone()]);
        let accepted = [test_body(&files[0],10),test_body(&files[2],10)];
        let missing = [test_body(&files[1],11)];
        assert!(choose_focus_swap(&accepted,&missing,&mentioned,&direct).is_none());
        let accepted = [test_body(&files[0],12),test_body(&files[2],10)];
        let swap = choose_focus_swap(&accepted,&missing,&mentioned,&direct).unwrap();
        assert_eq!(swap.victim.0,files[0]);
        assert_eq!(swap.replacement.0,files[1]);
        // An offered prefix is protected even if covered by the original
        // focus body and absent from the final admitted header ranges.
        let preview = FocusSwap {victim:(files[0].clone(),1,500),
            replacement:(files[1].clone(),301,600),victim_bytes:12,replacement_bytes:11};
        assert!(!preview.preserves_headers(&[(files[0].clone(),1,250)]));
        assert!(!preview.preserves_headers(&[(files[0].clone(),500,550)]));
        assert!(preview.preserves_headers(&[(files[0].clone(),501,550)]));
        assert!(preview.preserves_headers(&[(files[1].clone(),1,250)]));
        let mut strong = accepted.clone();
        strong[0].tier.3=18;
        assert!(choose_focus_swap(&strong,&missing,&mentioned,&direct).is_none());

        // The named file has a late nonprecise raw hit after its first
        // generic body. Detect it in the whole catalog, not just the current
        // candidate, and suppress the additional representative.
        let node = |file: &str, name: &str, anchor: Option<usize>| Candidate {
            file:file.into(), sym:Symbol {ln:300,end:500,depth:0,kind:"fn".into(),
                name:name.into(),sig:format!("fn {name}()"),exp:true},
            unique:true,exact:false,anchor,precise:false,overlap:0,path:true,targets:vec![],weight:17,
        };
        let graph = Catalog { nodes:vec![node(&files[1],"main_gateway",None),
            node(&files[0],"ordinary",None),node(&files[1],"later_raw",Some(420))], order:vec![0,1,2] };
        let late_direct=direct_focus_files(&graph,&[]);
        assert!(late_direct.contains(&files[1]));
        assert!(choose_focus_swap(&accepted,&missing,&mentioned,&late_direct).is_none());
        let mut represented = [accepted[0].clone(),accepted[1].clone(),test_body(&files[1],3)];
        // Equal and higher comparable tiers already cover the file's role.
        assert!(choose_focus_swap(&represented,&missing,&mentioned,&direct).is_none());
        represented[2].tier.3=18;
        assert!(choose_focus_swap(&represented,&missing,&mentioned,&direct).is_none());
        // A little lower-tier helper is incidental, not the representative.
        // It must not suppress the one otherwise-safe swap.
        represented[2].tier.3=12;
        let swap=choose_focus_swap(&represented,&missing,&mentioned,&direct).unwrap();
        assert_eq!(swap.victim.0,files[0]);
        assert_eq!(swap.replacement.0,files[1]);
        assert!(choose_focus_swap(&represented,&missing,&mentioned,&late_direct).is_none(),
            "late raw evidence is still an absolute prohibition");
    }

    #[test]
    fn polaris_focus_single_swap_requires_real_pack_admission_and_preserves_ranges() {
        let lines = HashMap::from([
            ("a.rs".to_owned(),Arc::new(vec!["generic ordinary long body".to_owned()])),
            ("b.rs".to_owned(),Arc::new(vec!["named body".to_owned()])),
            ("raw.rs".to_owned(),Arc::new(vec!["actual later raw complete body".to_owned()])),
            ("exact.rs".to_owned(),Arc::new(vec!["explicit selected body".to_owned()])),
        ]);
        let bytes = |f:&str| block_size(f,&lines[f],1,1);
        let make = || FocusSwap {victim:("a.rs".into(),1,1),replacement:("b.rs".into(),1,1),
            victim_bytes:bytes("a.rs"),replacement_bytes:bytes("b.rs")};
        let a = BTreeMap::from([("a.rs".to_owned(),vec![(1,1)]),
            ("raw.rs".to_owned(),vec![(1,1)]),("exact.rs".to_owned(),vec![(1,1)])]);
        let used = bytes("a.rs")+bytes("raw.rs")+bytes("exact.rs");
        let mut included=a.clone();
        let mut omitted=Vec::new();
        let mut spent=used;
        assert!(!make().apply(&mut included,&mut omitted,&mut spent,&lines,false));
        assert_eq!(included,a);
        assert_eq!(spent,used);
        included.insert("b.rs".into(),vec![(1,1)]);
        assert!(!make().apply(&mut included,&mut omitted,&mut spent,&lines,true));
        included=a.clone();
        omitted.push(("b.rs".into(),1,1));
        assert!(!make().apply(&mut included,&mut omitted,&mut spent,&lines,true));
        omitted.clear();
        // This overlap stands for a separately accepted exact or helper
        // range. No replacement is permitted if material would be shared.
        included.get_mut("a.rs").unwrap().push((1,1));
        assert!(!make().apply(&mut included,&mut omitted,&mut spent,&lines,true));
        included=a.clone();
        assert!(make().apply(&mut included,&mut omitted,&mut spent,&lines,true));
        assert!(included["a.rs"].is_empty());
        assert_eq!(included["b.rs"],vec![(1,1)]);
        assert_eq!(included["raw.rs"],a["raw.rs"]);
        assert_eq!(included["exact.rs"],a["exact.rs"]);
        assert_eq!(omitted,vec![("a.rs".into(),1,1)]);
        assert_eq!(spent,used-bytes("a.rs")+bytes("b.rs"));
        assert!(spent<=used);
    }

    #[test]
    fn polaris_focus_named_coarse_file_gets_one_complete_implementation() {
        let dir = tempfile::tempdir().unwrap();
        let files = ["demo/router.rs", "demo/events.rs", "demo/gateway.rs"]
            .map(str::to_owned).to_vec();
        let mut bodies = Vec::new();
        for (file, name) in files.iter().zip(["alpha", "beta", "gamma"]) {
            let mut body = format!("pub fn entry_{name}() -> &\'static str {{\n");
            for i in 0..400 {
                body.push_str(&format!("    let _padding_{i} = \"{}\";\n",
                    "x".repeat(if name=="gamma" {110} else {114})));
            }
            body.push_str(&format!("    \"TRACE_{name}\"\n}}"));
            // Place complete bodies beyond both the ordinary and explicit
            // bulk header. A replacement that overlaps an already admitted
            // preview must conservatively remain on the old path.
            let text = format!("{}{body}\n\nfn side_{name}() -> u32 {{\n    1\n}}\n", "\n".repeat(300));
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, &text).unwrap();
            assert!(body.len() > 50_062 && body.len() < 64 * 1024);
            bodies.push(body);
        }
        let ws = Workspace::open(dir.path(), None, &[]).unwrap();
        for prefixes in [false, true] {
            let selections = files.iter().map(|f| if prefixes {
                Selection { file: f.clone(), start: Some(1), end: Some(250), ..Default::default() }
            } else {
                Selection { file: f.clone(), full: true, ..Default::default() }
            }).collect::<Vec<_>>();
            let ordinary = Evidence { task: "demo architecture".into(), hits: vec![], want_tests: false };
            let plain = ws.assemble_focused(&selections, &[], &ordinary).unwrap();
            assert!(plain.text.contains(bodies[0].as_str()) && plain.text.contains(bodies[1].as_str()));
            assert!(!plain.text.contains("TRACE_gamma"), "three full bodies exceed original focus budget");
            let named = Evidence { task: "demo architecture gateway".into(), hits: vec![], want_tests: false };
            let result = ws.assemble_focused(&selections, &[], &named).unwrap();
            assert!(result.text.contains(bodies[0].as_str()) && result.text.contains(bodies[2].as_str()),
                "coarse explicitly named file must contribute its complete real implementation; prefixes={prefixes}");
            assert!(!result.text.contains("TRACE_beta"), "do not increase the original focus budget");
            assert!(result.text.lines().any(|l| l.starts_with("- demo/events.rs:301-")),
                "truthful omitted victim source ledger");

            let late = || Anchor { file:files[2].clone(),ln:300+bodies[2].lines().count()+2,
                text:"fn side_gamma() -> u32 {".into(),precise:false };
            let raw_only = Evidence { task:"demo architecture".into(),hits:vec![late()],want_tests:false };
            let named_raw = Evidence { task:"demo architecture gateway".into(),hits:vec![late()],want_tests:false };
            let baseline = ws.assemble_focused(&selections,&[],&raw_only).unwrap();
            let unchanged = ws.assemble_focused(&selections,&[],&named_raw).unwrap();
            assert_eq!(baseline.text,unchanged.text,"late direct hit must suppress the extra named body");
            assert!(unchanged.text.contains("fn side_gamma() -> u32 {\n    1\n}"));
            assert!(!unchanged.text.contains("TRACE_gamma"));

            // Multiple explicit definitions in the same file remain
            // authoritative, with no unrelated coarse representative.
            let exact = vec![Selection { file: files[1].clone(),
                symbols: vec!["entry_beta".into(),"side_beta".into()], ..Default::default() }];
            let explicit = ws.assemble_focused(&exact, &[], &named).unwrap();
            assert!(explicit.text.contains(bodies[1].as_str()));
            assert!(explicit.text.contains("fn side_beta() -> u32 {\n    1\n}"));
            assert!(!explicit.text.contains("TRACE_gamma"));
        }

        // Genuine bulk-prefix case: the original first two generic bodies
        // each cover their user's 1-250 preview, so the later header admission
        // is skipped as already covered. Neither body is a permissible payer.
        let overlap_dir = tempfile::tempdir().unwrap();
        for (i, (file,name)) in files.iter().zip(["alpha","beta","gamma"]).enumerate() {
            let prefix = if i == 2 { "\n".repeat(300) } else { String::new() };
            let text = format!("{prefix}{}\n\nfn side_{name}() -> u32 {{\n    1\n}}\n", bodies[i]);
            let path = overlap_dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let overlap_ws = Workspace::open(overlap_dir.path(), None, &[]).unwrap();
        let bulk = files.iter().map(|file| Selection { file: file.clone(),start:Some(1),end:Some(250),
            ..Default::default() }).collect::<Vec<_>>();
        let ordinary = Evidence {task:"demo architecture".into(),hits:vec![],want_tests:false};
        let named = Evidence {task:"demo architecture gateway".into(),hits:vec![],want_tests:false};
        let before = overlap_ws.assemble_focused(&bulk,&[],&ordinary).unwrap();
        let after = overlap_ws.assemble_focused(&bulk,&[],&named).unwrap();
        assert!(before.text.contains(bodies[0].as_str()) && before.text.contains(bodies[1].as_str()));
        assert!(!before.text.contains("TRACE_gamma"));
        assert_eq!(before.text,after.text,"already-covered explicit 1-250 preview remains intact");
    }

    #[test]
    fn polaris_focus_lower_tier_helper_does_not_suppress_named_implementation() {
        let dir=tempfile::tempdir().unwrap();
        let files=["demo/router.rs","demo/events.rs","demo/gateway.rs"].map(str::to_owned).to_vec();
        let mut bodies=Vec::new();
        for (file,name) in files.iter().zip(["alpha","beta","gamma"]) {
            // Each complete entry body calls two ordinary local helpers. The
            // entry bodies therefore have a higher graph tier than each
            // individual helper, while all three entries have the same tier.
            let mut body=format!("pub fn entry_{name}() -> &\'static str {{\n    let _ = side_{name}_one() + side_{name}_two();\n");
            for i in 0..400 {
                body.push_str(&format!("    let _padding_{i} = \"{}\";\n",
                    "x".repeat(if name=="gamma" {110} else {114})));
            }
            body.push_str(&format!("    \"REPRESENTATIVE_{name}\"\n}}"));
            let text=format!("{}{body}\n\nfn side_{name}_one() -> u32 {{\n    1\n}}\n\nfn side_{name}_two() -> u32 {{\n    2\n}}\n","\n".repeat(300));
            let path=dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path,text).unwrap();
            assert!(body.len()>50_062 && body.len()<64*1024);
            bodies.push(body);
        }
        let ws=Workspace::open(dir.path(),None,&[]).unwrap();
        let ordinary=Evidence {task:"demo architecture".into(),hits:vec![],want_tests:false};
        let named=Evidence {task:"demo architecture gateway".into(),hits:vec![],want_tests:false};
        let graph=ws.catalog(&files,&named.task,&[],false);
        let tier=|name:&str| {
            let r=graph.nodes.iter().find(|n|n.sym.name==name).unwrap().rank(true);
            (r.0,r.1,r.2,r.3)
        };
        assert_eq!(tier("entry_alpha"),tier("entry_gamma"));
        assert_eq!(tier("entry_beta"),tier("entry_gamma"));
        assert!(tier("side_gamma_one")<tier("entry_gamma") && tier("side_gamma_two")<tier("entry_gamma"),
            "the incidental helper must demonstrably be weaker in the actual graph");
        for prefixes in [false,true] {
            let selections=files.iter().map(|file| if prefixes {
                Selection {file:file.clone(),start:Some(1),end:Some(250),..Default::default()}
            } else {
                Selection {file:file.clone(),full:true,..Default::default()}
            }).collect::<Vec<_>>();
            let old=ws.assemble_focused(&selections,&[],&ordinary).unwrap();
            assert!(old.text.contains(bodies[0].as_str()) && old.text.contains(bodies[1].as_str()));
            assert!(!old.text.contains("REPRESENTATIVE_gamma"));
            assert!(old.text.contains("fn side_gamma_one() -> u32 {\n    1\n}")
                && old.text.contains("fn side_gamma_two() -> u32 {\n    2\n}"),
                "the lower-tier helper must actually be admitted in the baseline");
            let result=ws.assemble_focused(&selections,&[],&named).unwrap();
            assert!(result.text.contains(bodies[0].as_str()) && result.text.contains(bodies[2].as_str()),
                "complete requested representative survives even with an admitted lower-tier helper; prefixes={prefixes}");
            assert!(!result.text.contains("REPRESENTATIVE_beta"));
            assert!(result.text.contains("fn side_gamma_one() -> u32 {\n    1\n}")
                && result.text.contains("fn side_gamma_two() -> u32 {\n    2\n}"),
                "do not remove previously admitted lower-tier same-file material");
        }
    }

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
