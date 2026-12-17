//! Bounded, request-local call hints for the selector and the verbatim assembler.
//! Edges help rank definitions. They are never returned as verified runtime behavior.
use super::*;

const MAX_SCAN_BYTES: usize = 3 * 1024 * 1024;
const MAX_FILES: usize = 32;

pub(super) fn is_head(start: usize, end: usize) -> bool {
    start == 1 && (150..=MAX_FULL_SELECTION_LINES).contains(&end)
}

pub(super) struct Source {
    pub(super) entry: FileEntry,
    calls: HashMap<usize, Vec<String>>,
}

pub(super) struct Candidate {
    pub(super) file: String,
    pub(super) sym: Symbol,
    pub(super) unique: bool,
    pub(super) anchor: Option<usize>,
    pub(super) score: usize,
    pub(super) targets: Vec<usize>,
}

impl Candidate {
    pub(super) fn selection(&self) -> Selection {
        let mut sel = Selection { file: self.file.clone(), ..Default::default() };
        if self.unique {
            sel.symbols.push(self.sym.name.clone());
        } else {
            sel.start = Some(self.sym.ln);
            sel.end = Some(self.sym.end);
        }
        sel
    }
}

pub(super) struct Catalog {
    pub(super) nodes: Vec<Candidate>,
    pub(super) order: Vec<usize>,
}

impl Workspace {
    fn source(&self, file: &str, lines: &[String]) -> Arc<Source> {
        if let Some(src) = self.sources.lock().unwrap().get(file) {
            return src.clone();
        }
        let entry = scan_source(&lines.join("\n"), file);
        let code = if file.ends_with(".go") {
            go::code(&lines.join("\n"))
        } else {
            stripped_depth(lines, file.ends_with(".rs")).0
        };
        static CALL: OnceLock<Regex> = OnceLock::new();
        let call = CALL.get_or_init(|| Regex::new(r"\b([A-Za-z_$][A-Za-z0-9_$]*)\s*\(").unwrap());
        let mut calls = HashMap::new();
        for sym in &entry.syms {
            if !matches!(sym.kind.as_str(), "fn" | "method" | "const")
                || (sym.kind == "const" && sym.depth != 0)
                || sym.ln == 0 || sym.ln > sym.end || sym.end > code.len()
            {
                continue;
            }
            let mut names: Vec<String> = Vec::new();
            for line in &code[sym.ln - 1..sym.end] {
                if names.len() >= 64 { break; }
                let line = if file.ends_with(".py") { line.split('#').next().unwrap_or("") } else { line };
                for cap in call.captures_iter(line) {
                    let name = &cap[1];
                    let before = line[..cap.get(1).unwrap().start()].trim_end();
                    if before.ends_with(['.', ':']) || name == sym.name || stop_word(name)
                        || names.iter().any(|n| n == name)
                    {
                        continue;
                    }
                    names.push(name.to_owned());
                    if names.len() == 64 { break; }
                }
            }
            if !names.is_empty() { calls.insert(sym.ln, names); }
        }
        let src = Arc::new(Source { entry, calls });
        self.sources.lock().unwrap().insert(file.to_owned(), src.clone());
        src
    }

    pub(super) fn catalog(
        &self, files: &[String], task: &str, hits: &[SearchRow], want_tests: bool,
    ) -> Catalog {
        let terms = split_code_words(task).into_iter().filter(|w| !stop_word(w))
            .take(24).collect::<HashSet<_>>();
        let names = task.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '/' | '\\'))
            .collect::<HashSet<_>>();
        let mut nodes = Vec::new();
        let mut sources = Vec::new();
        let mut defs: HashMap<&str, HashMap<String, usize>> = HashMap::new();
        let mut remaining = MAX_SCAN_BYTES;
        for file in files.iter().filter(|f| is_code_file(f)).take(MAX_FILES) {
            if remaining == 0 { break; }
            let Ok(lines) = self.cached_lines(file) else { continue };
            let size = lines.iter().map(|l| l.len() + 1).sum::<usize>();
            if size > remaining { continue; }
            remaining -= size;
            let src = self.source(file, &lines);
            let path_hit = split_code_words(file).iter().any(|w| terms.contains(w));
            let mut counts = HashMap::new();
            for s in &src.entry.syms { *counts.entry(s.name.as_str()).or_insert(0usize) += 1; }
            let start = nodes.len();
            let tests = candidates::test_ranges(file, &src.entry, &lines);
            for sym in &src.entry.syms {
                if sym.ln == 0 || sym.ln > sym.end || sym.end > lines.len()
                    || matches!(sym.kind.as_str(), "impl" | "mod" | "prop")
                    || (sym.kind == "const" && sym.depth != 0 && !names.contains(sym.name.as_str()))
                    || (!want_tests && tests.iter().any(|&(a, b)| a <= sym.ln && sym.ln <= b))
                {
                    continue;
                }
                let anchor = hits.iter().find(|h| h.file == *file && (sym.ln..=sym.end).contains(&h.ln)).map(|h| h.ln);
                let exact = sym.name.len() >= 3 && names.contains(sym.name.as_str());
                let overlap = split_code_words(&sym.name).iter().filter(|w| terms.contains(*w)).count();
                let score = 128 * usize::from(exact) + 24 * usize::from(anchor.is_some())
                    + 8 * overlap + 4 * usize::from(path_hit)
                    + 2 * usize::from(sym.exp) + usize::from(sym.depth == 0);
                let unique = counts[sym.name.as_str()] == 1;
                if unique && matches!(sym.kind.as_str(), "fn" | "const") {
                    defs.entry(file.as_str()).or_default().insert(sym.name.clone(), nodes.len());
                }
                nodes.push(Candidate {
                    file: file.clone(), sym: sym.clone(), unique, anchor, score, targets: Vec::new(),
                });
            }
            sources.push((file, src, start..nodes.len()));
        }

        // No global name guessing. A bare call must bind locally or through a resolved import.
        let mut incoming = vec![0usize; nodes.len()];
        for (file, src, range) in sources {
            let mut bindings = HashMap::new();
            for imp in &src.entry.imports {
                if let Some(target) = resolve_specifier(&imp.from, file, &self.allowed) {
                    let original = imp.orig.as_ref().unwrap_or(&imp.name);
                    if let Some(&i) = defs.get(target.as_str()).and_then(|d| d.get(original)) {
                        bindings.insert(imp.name.as_str(), i);
                    }
                }
            }
            let local = defs.get(file.as_str());
            for i in range {
                let Some(calls) = src.calls.get(&nodes[i].sym.ln) else { continue };
                let mut external = HashSet::new();
                for name in calls {
                    let Some(&j) = local.and_then(|d| d.get(name))
                        .or_else(|| bindings.get(name.as_str())) else { continue };
                    if i == j || nodes[i].targets.contains(&j) { continue; }
                    nodes[i].targets.push(j);
                    incoming[j] += 1;
                    if nodes[j].file != *file {
                        external.insert(nodes[j].file.clone());
                        incoming[j] += 2;
                    }
                }
                nodes[i].score += nodes[i].targets.len().min(24) + 2 * external.len().min(6);
            }
        }
        for (i, n) in nodes.iter_mut().enumerate() { n.score += incoming[i].min(8); }
        // Boost both sides of a module boundary, including a wrapper's local implementation.
        // Compute the bounded bonuses from one snapshot, so cycles cannot amplify scores.
        let mut boundary = vec![0usize; nodes.len()];
        let mut bonus = vec![0usize; nodes.len()];
        for (i, node) in nodes.iter().enumerate() {
            for &j in &node.targets {
                bonus[i] = bonus[i].max(nodes[j].score.min(24) / 3);
                if node.file != nodes[j].file {
                    boundary[j] = boundary[j].max((node.score / 3).min(10));
                }
            }
        }
        let mut downstream = boundary.clone();
        for (i, node) in nodes.iter().enumerate() {
            if boundary[i] == 0 { continue; }
            for &j in &node.targets {
                if nodes[j].file == node.file && nodes[j].targets.len() >= 2 {
                    downstream[j] = downstream[j].max(boundary[i].saturating_sub(1));
                }
            }
        }
        for (i, node) in nodes.iter_mut().enumerate() {
            node.score += bonus[i] + downstream[i];
        }
        let mut order = (0..nodes.len()).collect::<Vec<_>>();
        order.sort_by_key(|&i| std::cmp::Reverse(nodes[i].score));
        Catalog { nodes, order }
    }
}

impl Workspace {
    /// Refine coarse selections after the model has identified the relevant modules.
    /// Keep precise lines and symbols ahead of inferred bodies, without a second model call.
    pub(crate) fn focus_sources(
        &self, task: &str, selections: Vec<Selection>, want_tests: bool,
    ) -> Vec<Selection> {
        let mut files = Vec::new();
        let mut coarse = HashMap::new();
        let mut exact = Vec::new();
        let mut rest = Vec::new();
        let mut broad = HashSet::new();
        for sel in selections {
            let Ok(file) = self.normalize_input_path(&sel.file) else {
                rest.push(sel);
                continue;
            };
            let whole = sel.symbols.is_empty() && sel.start.is_none() && sel.lines.is_none();
            let head = sel.start.zip(sel.end).is_some_and(|(s, e)| is_head(s, e))
                && sel.symbols.is_empty() && sel.lines.is_none();
            if is_code_file(&file) && (want_tests || !is_test_or_fixture_path(&file)) {
                if !files.contains(&file) { files.push(file.clone()); }
                if (whole || head) && files.len() <= MAX_FILES
                    && self.cached_lines(&file).is_ok_and(|l| l.len() > MAX_FULL_SELECTION_LINES)
                {
                    coarse.insert(file.clone(), sel.end.unwrap_or(0));
                    if whole { broad.insert(file); }
                }
            }
            if whole || head { rest.push(sel); } else { exact.push(sel); }
        }
        // Honor a specific range request. Multiple large prefixes are a common selector
        // approximation for a module inventory, not evidence of its implementation.
        if broad.is_empty() && coarse.len() < 2 {
            exact.extend(rest);
            return exact;
        }
        let graph = self.catalog(&files, task, &[], want_tests);
        let mut budget = MAX_ASSEMBLED_BYTES * 3 / 5;
        let mut added = HashMap::new();
        let mut first = HashSet::new();
        let mut ranked = Vec::new();
        for i in graph.order {
            let node = &graph.nodes[i];
            let file = &node.file;
            let sym = &node.sym;
            let Some(&end) = coarse.get(file) else { continue };
            if !matches!(sym.kind.as_str(), "fn" | "method" | "const" | "type")
                || (!broad.contains(file) && sym.end <= end)
                || (node.targets.is_empty() && !task.contains(&sym.name) && !sym.exp)
            {
                continue;
            }
            // Prefer distinct modules on near-ties, without crowding out the main chain.
            let score = node.score + 2 * usize::from(first.insert(file.as_str()));
            ranked.push((std::cmp::Reverse(score), node));
        }
        ranked.sort_by_key(|&(score, _)| score);
        for (_, node) in ranked {
            let file = &node.file;
            let sym = &node.sym;
            let count = added.entry(file.clone()).or_insert(0usize);
            if *count >= 5 { continue; }
            let Ok(lines) = self.cached_lines(file) else { continue };
            let start = expand_leading_comments(&lines, sym.ln);
            let bytes = lines[start - 1..sym.end].iter().map(|l| l.len() + 1).sum::<usize>()
                + file.len() + 32;
            if bytes > budget { continue; }
            budget -= bytes;
            exact.push(Selection {
                file: file.clone(), start: Some(start), end: Some(sym.end), ..Default::default()
            });
            *count += 1;
        }
        // Only replace a whole-file preview when the file actually contributed a body.
        // A precise prefix remains a real request and is still included if it fits.
        exact.extend(rest.into_iter().filter(|sel| {
            sel.start.is_some() || !sel.symbols.is_empty() || sel.lines.is_some()
                || self.normalize_input_path(&sel.file).map_or(true, |f| {
                added.get(&f).copied().unwrap_or(0) == 0
            })
        }));
        exact
    }
}
